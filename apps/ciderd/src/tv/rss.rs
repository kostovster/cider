// cider has no RSS-feed method on the `Indexer` trait, so the feed is approximated through the existing search surface.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use cider_core::{
    BetterCopy, Episode, EpisodeHistoryKind, EpisodeIndex, GrabTargetKind, LeafWant, LibraryState,
    QualityProfile, SEASON_PACK_MIN_EPISODES, SPAN_FALLBACK_EMPTY_CYCLES, SearchTurn, SearchedItem,
    SeasonAirDates, SeasonNumbers, Series, Sought,
};
use cider_download::{FileSelection, ReleaseUrlKind};
use cider_events::{EpisodeGrabbed, Event, EventBus};
use cider_import::{ImportError, settle};
use cider_search::{
    AdapterCache, Diagnosed, GrabRelease, IndexerFailures, PushRequest, PushTarget, ReleaseView,
    SearchService, SearchServiceError, SearchTarget,
};
use cider_storage::{
    ActivitySubject, ConsecutiveFailures, EpisodeWithFile, GrabClaim, GrabRecord, GrabTarget,
    GrabbedBy, IndexerRecord, NewEpisodeHistory, RetryScope, SearchCycle, SearchEnd, Storage,
    StorageError, WebhooksSettings,
};
use tokio::sync::Notify;

use super::TvCollaborators;
use super::acquisition::{self, TvMatch, TvQueryForm, episode_query, matches, season_pack_query};
use crate::acquire;
use crate::acquire::engine;
use crate::acquire::query::{self, AcquisitionQuery, SearchCategories};
use crate::acquire::strategy::{
    self, Candidate, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
};
use crate::acquire::{ClientRouter, StoredClients, VIDEO_TRANSPORTS};
use crate::search_budget::SEARCH_MONITORED_BUDGET;

/// Auto-grab every monitored, file-less episode of ONE series right now, without
/// the recheck throttle (an explicit operator action always searches) but still gated
/// on the wanted predicate, so only wanted episodes are auto-grabbed. Records the
/// same `Grabbed` history + `grab_history` typed-target rows the loop records, and
/// returns the run tally.
///
/// A failed indexer list — or a plan / grab inputs failure — is a real backend
/// failure, not "nothing to grab": it surfaces as `errored: 1`.
pub async fn search_series_missing_now(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    events: &EventBus,
    router: Arc<dyn ClientRouter>,
    series: &Series,
    now: Timestamp,
) -> cider_api::SearchMissingSummary {
    let strategy = match TvAcquisition::new(storage, adapter_cache, events, router).await {
        Ok(strategy) => strategy,
        Err(err) => {
            tracing::warn!(series_id = series.id, error = %err, "search-missing could not list indexers");
            return cider_api::SearchMissingSummary::errored();
        }
    };
    let visit = SeriesVisit {
        series: series.clone(),
        seeking: Seeking::Missing,
    };
    match engine::run_search_missing(
        &strategy,
        &visit,
        engine::advancing_from(now),
        SEARCH_MONITORED_BUDGET,
    )
    .await
    {
        Ok(metrics) => metrics.into_summary(),
        Err(err) => {
            tracing::warn!(series_id = series.id, error = %err, "search-missing failed for a series");
            cider_api::SearchMissingSummary::errored()
        }
    }
}

/// Run the TV RSS sync loop forever, a cycle at once whenever `wake` is
/// notified. Each cycle re-reads its cadence and per-series re-search floor
/// from the `webhooks_settings` row, so a change applies without a restart.
///
/// Each tick routes its grabs over the download-client rows stored at that
/// tick; a per-series or per-indexer failure never aborts it.
pub async fn run_rss_sync_loop(collaborators: Arc<TvCollaborators>, wake: Arc<Notify>) {
    let collaborators = &collaborators;
    crate::reload::every_or_woken(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        &wake,
        (),
        move |settings: WebhooksSettings, ()| async move {
            let min_recheck = crate::reload::window(settings.rss_min_recheck_secs);
            // `rss_sync_tick` logs its own per-tick metrics; the returned value is
            // only read by the in-crate tests.
            let _metrics = rss_sync_tick(
                collaborators.storage(),
                collaborators.adapter_cache(),
                collaborators.events(),
                min_recheck,
                Timestamp::now,
            )
            .await;
        },
    )
    .await;
}

async fn rss_sync_tick<C>(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    events: &EventBus,
    min_recheck: SignedDuration,
    clock: C,
) -> Option<TickMetrics>
where
    C: Fn() -> Timestamp + Send + Sync,
{
    let clients = Arc::new(StoredClients::new(storage.clone(), adapter_cache.clone()));
    // Searching would only grab into a refusal. While another client taking an
    // episode release builds, a grab passes over a blocked one, so that tick
    // still runs.
    match clients
        .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
        .await
    {
        Ok(None) => {
            Some(rss_sync_once(storage, adapter_cache, events, clients, min_recheck, clock).await)
        }
        Ok(Some(detail)) => {
            tracing::warn!(detail = %detail, "tv rss sync: no download client taking an episode release is a permitted egress target; skipping this tick");
            None
        }
        Err(err) => {
            tracing::warn!(error = %err, "tv rss sync could not read the download clients; retrying next interval");
            None
        }
    }
}

// A binary crate has no `lib` target, so out-of-crate integration tests cannot reach it.
async fn rss_sync_once<C>(
    storage: &Storage,
    adapter_cache: &AdapterCache,
    events: &EventBus,
    router: Arc<dyn ClientRouter>,
    min_recheck: SignedDuration,
    clock: C,
) -> TickMetrics
where
    C: Fn() -> Timestamp + Send + Sync,
{
    let strategy = match TvAcquisition::new(storage, adapter_cache, events, router).await {
        Ok(strategy) => strategy,
        Err(err) => {
            tracing::warn!(error = %err, "tv rss sync could not list indexers");
            return TickMetrics::default();
        }
    };
    engine::run_loop(&strategy, min_recheck, clock).await
}

struct SpanSeason {
    number: u16,
    missing: Vec<Episode>,
}

struct SyncInputs {
    profile: QualityProfile,
    episodes: Vec<EpisodeWithFile>,
    // Per-episode grab candidates: monitored, file-less, already aired.
    missing: Vec<Episode>,
    air_dates: SeasonAirDates,
    // Read once, so the per-episode query and grabbed event carry the real `SxxEyy` without a per-episode season re-query.
    seasons: SeasonNumbers,
    // An episode whose grab has since imported or failed is absent, so it re-opens for search.
    already_grabbed: HashSet<i64>,
    empty_cycles: HashMap<i64, u32>,
}

impl SyncInputs {
    fn episode_index(&self) -> EpisodeIndex {
        EpisodeIndex::of_series(&self.seasons, self.episodes.iter().map(|row| &row.episode))
    }

    fn pack_seasons(&self, now: Timestamp) -> Vec<(u16, Vec<Episode>)> {
        pack_eligible_seasons(
            &self.episodes,
            &self.air_dates,
            &self.seasons,
            &self.already_grabbed,
            &self.empty_cycles,
            now,
        )
    }

    fn span_seasons(&self, now: Timestamp) -> Vec<SpanSeason> {
        self.pack_seasons(now)
            .into_iter()
            .filter(|(_, missing)| {
                missing.first().is_some_and(|episode| {
                    self.empty_cycles
                        .get(&episode.season_id)
                        .is_some_and(|&cycles| SPAN_FALLBACK_EMPTY_CYCLES <= cycles)
                })
            })
            .map(|(number, missing)| SpanSeason { number, missing })
            .collect()
    }

    fn wants_episode(&self, episode_id: i64) -> bool {
        !self.already_grabbed.contains(&episode_id)
            && self.missing.iter().any(|episode| episode.id == episode_id)
    }
}

// What one visit of a series seeks: its missing episodes, or copies better
// than the files its held episodes keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seeking {
    Missing,
    BetterCopies,
}

#[derive(Debug)]
struct SeriesVisit {
    series: Series,
    seeking: Seeking,
}

// The held episodes of a series the loop seeks a better copy of.
struct HeldEpisodes {
    profile: QualityProfile,
    seasons: SeasonNumbers,
    index: EpisodeIndex,
    // Monitored, aired, holding a file and no open grab, each with the better
    // copy the files backing it may take.
    better: Vec<(Episode, BetterCopy)>,
}

impl HeldEpisodes {
    fn improved_by(self, release: &ReleaseView) -> impl Iterator<Item = Episode> + use<'_> {
        self.better
            .into_iter()
            .filter(|(_, better)| strategy::is_better_copy(better, release))
            .map(|(episode, _)| episode)
    }

    fn seeks(&self, episode_id: i64, better: &BetterCopy) -> bool {
        self.better
            .iter()
            .any(|(episode, sought)| episode.id == episode_id && sought == better)
    }
}

async fn series_profile(
    storage: &Storage,
    series: &Series,
) -> Result<Option<QualityProfile>, ImportError> {
    let Some(record) = storage
        .quality_profiles()
        .by_id(series.quality_profile_id)
        .await?
    else {
        tracing::warn!(
            series_id = series.id,
            quality_profile_id = series.quality_profile_id,
            "tv rss sync: series references a missing quality profile; skipping",
        );
        return Ok(None);
    };
    Ok(Some(record.profile))
}

// `Ok(None)`: no better copy to seek, for want of a quality profile or of a
// held episode that may take one.
async fn load_better_copies(
    storage: &Storage,
    series: &Series,
    now: Timestamp,
) -> Result<Option<HeldEpisodes>, ImportError> {
    let Some(profile) = series_profile(storage, series).await? else {
        return Ok(None);
    };
    let episodes = storage
        .episodes()
        .by_series_with_file_presence(series.id)
        .await?;
    let held: Vec<i64> = episodes
        .iter()
        .filter(|row| row.episode.monitored && row.has_file)
        .map(|row| row.episode.id)
        .collect();
    if held.is_empty() {
        return Ok(None);
    }
    let open: HashSet<i64> = storage
        .episode_history()
        .open_grabbed_episode_ids(series.id)
        .await?
        .into_iter()
        .collect();
    let files = storage.episode_files().held_by_episodes(&held).await?;
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let seasons = storage.seasons().numbers(series.id).await?;
    let index = EpisodeIndex::of_series(&seasons, episodes.iter().map(|row| &row.episode));
    let better: Vec<(Episode, BetterCopy)> = episodes
        .into_iter()
        .filter(|row| row.episode.monitored)
        .filter_map(|row| {
            let downloading = open.contains(&row.episode.id);
            let airing = air_dates.airing(row.episode.season_id, row.episode.aired_at);
            // An open grab, a better copy's included, is never joined by another,
            // and an episode that has not aired is never searched.
            let better = (!downloading && airing.has_aired(now))
                .then(|| settle::episode_better_copy(&profile, &files, row.episode.id))
                .flatten();
            let state = cider_core::episode_state(row.has_file, downloading, airing, now);
            match cider_core::leaf_want(state, better) {
                Some(LeafWant::BetterCopy(better)) => Some((row.episode, better)),
                Some(LeafWant::File) | None => None,
            }
        })
        .collect();
    Ok((!better.is_empty()).then_some(HeldEpisodes {
        profile,
        seasons,
        index,
        better,
    }))
}

// `Ok(None)`: nothing to search, for want of a quality profile or of a wanted
// episode; the manual picker and per-episode grab never come through here.
async fn load_sync_inputs(
    storage: &Storage,
    series: &Series,
    now: Timestamp,
) -> Result<Option<SyncInputs>, ImportError> {
    let Some(profile) = series_profile(storage, series).await? else {
        return Ok(None);
    };
    let episodes = storage
        .episodes()
        .by_series_with_file_presence(series.id)
        .await?;
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let missing: Vec<Episode> = episodes
        .iter()
        .filter(|row| {
            cider_core::episode_is_wanted(
                row.episode.monitored,
                row.has_file,
                air_dates.airing(row.episode.season_id, row.episode.aired_at),
                now,
            )
        })
        .map(|row| row.episode.clone())
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let seasons = storage.seasons().numbers(series.id).await?;
    let already_grabbed = storage
        .episode_history()
        .open_grabbed_episode_ids(series.id)
        .await?
        .into_iter()
        .collect();
    let empty_cycles = storage.seasons().empty_search_cycles(series.id).await?;
    Ok(Some(SyncInputs {
        profile,
        episodes,
        missing,
        air_dates,
        seasons,
        already_grabbed,
        empty_cycles,
    }))
}

// The seasons searched as one pack at `now`, each season's number with the
// missing monitored episodes the pack is for, ascending by number: a season of
// at least `SEASON_PACK_MIN_EPISODES` monitored episodes all missing, or one
// whose missing episodes `takes_pack_fallback` after its empty cycles.
fn pack_eligible_seasons(
    episodes: &[EpisodeWithFile],
    air_dates: &SeasonAirDates,
    seasons: &SeasonNumbers,
    already_grabbed: &HashSet<i64>,
    empty_cycles: &HashMap<i64, u32>,
    now: Timestamp,
) -> Vec<(u16, Vec<Episode>)> {
    let mut by_season: HashMap<i64, Vec<(&Episode, LibraryState)>> = HashMap::new();
    for row in episodes.iter().filter(|row| row.episode.monitored) {
        let state = cider_core::episode_state(
            row.has_file,
            already_grabbed.contains(&row.episode.id),
            air_dates.airing(row.episode.season_id, row.episode.aired_at),
            now,
        );
        by_season
            .entry(row.episode.season_id)
            .or_default()
            .push((&row.episode, state));
    }
    let mut eligible: Vec<(u16, Vec<Episode>)> = Vec::new();
    for (season_id, rows) in by_season {
        let states = || rows.iter().map(|(_, state)| *state);
        let fully_missing = SEASON_PACK_MIN_EPISODES <= rows.len()
            && states().all(|state| state == LibraryState::Missing);
        let cycles = empty_cycles.get(&season_id).copied().unwrap_or_default();
        if !fully_missing && !cider_core::takes_pack_fallback(cycles, states()) {
            continue;
        }
        let Some(number) = seasons.number_of(season_id) else {
            continue;
        };
        let covered = rows
            .iter()
            .filter(|(_, state)| *state == LibraryState::Missing)
            .map(|(episode, _)| (*episode).clone())
            .collect();
        eligible.push((number, covered));
    }
    eligible.sort_by_key(|(number, _)| *number);
    eligible
}

async fn search_season_pack(
    service: &SearchService<'_>,
    query: &AcquisitionQuery,
    series: &Series,
    season: u16,
    covered: &[Episode],
    profile: &QualityProfile,
    indexer_filter: &[String],
) -> Result<Diagnosed<Vec<ReleaseView>>, SearchServiceError> {
    let found = service
        .search_targeted_diagnosed(
            &query.text,
            &query.categories,
            indexer_filter,
            profile.clone(),
            season_target(series, covered),
        )
        .await?;
    let packs = found
        .kept
        .into_iter()
        .filter(|release| acquisition::is_season_pack(&cider_parser::parse(&release.title), season))
        .collect();
    Ok(Diagnosed {
        value: packs,
        unmatched: found.unmatched,
        failures: found.failures,
    })
}

// With only the series title exempt, the cliff reads `Trailer` as a companion-content tag and drops a real episode.
fn season_target(series: &Series, covered: &[Episode]) -> SearchTarget {
    acquisition::series_target(
        series,
        covered.iter().filter_map(|episode| episode.title.clone()),
    )
}

fn episode_target(series: &Series, episode: &Episode) -> SearchTarget {
    acquisition::series_target(series, episode.title.clone())
}

// One rule for a missing episode's grab and a better copy's alike: the episode
// and every sibling its release names (`is_sibling`) that is still missing, or
// held and improved by this release. One left out would be searched on its own
// and the same release pushed again for it.
async fn episode_coverage<F>(
    storage: &Storage,
    series: &Series,
    episode: Episode,
    season: u16,
    release: &ReleaseView,
    now: Timestamp,
    is_sibling: F,
) -> Result<SeasonCoverage, ImportError>
where
    F: Fn(&Episode) -> bool + Copy + Send + Sync,
{
    let missing = sibling_grab_coverage(storage, series.id, now, is_sibling).await?;
    let improved: Vec<Episode> = load_better_copies(storage, series, now)
        .await?
        .into_iter()
        .flat_map(|held| held.improved_by(release))
        .filter(is_sibling)
        .collect();
    Ok(SeasonCoverage::one(
        season,
        std::iter::once(episode)
            .chain(missing)
            .chain(improved)
            .collect(),
    ))
}

// The one grab row back-links the `Grabbed` row of every episode it covers, so
// the open-grab freeze gate joins each through to its status. A release with
// no coverage (a title naming no season) downloads whole for the series.
// allow-reason: a grab threads the storage + bus seams, the adapter cache its `.torrent` fetch is checked through, the client router, the series, the release, who chose it and its coverage; a wrapper struct would only relocate the arity.
#[allow(clippy::too_many_arguments)]
pub(in crate::tv) async fn grab_series_release(
    storage: &Storage,
    events: &EventBus,
    adapter_cache: &AdapterCache,
    router: &dyn ClientRouter,
    series: &Series,
    release: &GrabRelease,
    by: GrabbedBy,
    now: Timestamp,
    coverage: Option<SeasonCoverage>,
) -> Result<GrabRecord, ImportError> {
    let covered = coverage.as_ref().map(SeasonCoverage::ids);
    let target = covered.as_ref().map_or(
        PushTarget::Title {
            link: GrabTarget {
                kind: GrabTargetKind::Series,
                id: series.id,
            },
            pack: FileSelection::Whole,
        },
        |episode_ids| PushTarget::EpisodePack {
            series_id: series.id,
            episode_ids: episode_ids.clone(),
        },
    );
    let grab = {
        // The serving indexer's label routes a cookie-tracker `.torrent`
        // through its session. `pushed` keeps the grab registering until this
        // block ends, so the coverage the TV loop's claim reads as the grab's
        // scope is written first.
        let pushed = SearchService::new(storage, adapter_cache.clone())
            .push_release(
                PushRequest {
                    release,
                    fetch_by_label: true,
                    target,
                    by,
                    hint: None,
                    nzb: None,
                },
                router,
                now.as_second(),
            )
            .await
            .map_err(acquire::map_push_error)?;
        if let Some(covered) = &covered {
            record_series_grab_coverage(storage, covered, pushed.grab.id, &release.title, now)
                .await?;
        }
        pushed.grab
    };
    if let Some(coverage) = coverage {
        coverage.announce(events, series, &release.title);
    }
    Ok(grab)
}

// The one `EpisodeGrabbed` of a grab of `release_title` for `series`, naming the
// episodes of `season` it covered; a grab covering no episode publishes nothing.
fn announce_episode_grab<'covered, I>(
    events: &EventBus,
    series: &Series,
    season: u16,
    covered: I,
    release_title: &str,
) where
    I: IntoIterator<Item = &'covered Episode>,
{
    let mut episodes: Vec<u16> = covered.into_iter().map(|episode| episode.number).collect();
    episodes.sort_unstable();
    if !episodes.is_empty() {
        let tier = cider_parser::parse(release_title).quality_tier();
        let event = Event::EpisodeGrabbed(EpisodeGrabbed {
            series_id: series.id,
            series_title: series.title.clone(),
            season,
            episodes,
            release_name: release_title.to_owned(),
            quality: tier.is_classified().then_some(tier),
        });
        // A full bus never fails the grab, whose history has already landed.
        if let Err(err) = events.publish(event) {
            tracing::warn!(series_id = series.id, season, error = ?err, "tv grab could not publish EpisodeGrabbed");
        }
    }
}

pub(in crate::tv) struct SeasonCoverage {
    seasons: BTreeMap<u16, Vec<Episode>>,
}

impl SeasonCoverage {
    fn one(season: u16, episodes: Vec<Episode>) -> Self {
        Self {
            seasons: BTreeMap::from([(season, episodes)]),
        }
    }

    fn by_season(numbers: &SeasonNumbers, episodes: Vec<Episode>) -> Self {
        let seasons = episodes
            .into_iter()
            .filter_map(|episode| {
                numbers
                    .number_of(episode.season_id)
                    .map(|season| (season, episode))
            })
            .fold(BTreeMap::new(), |mut seasons, (season, episode)| {
                seasons.entry(season).or_insert_with(Vec::new).push(episode);
                seasons
            });
        Self { seasons }
    }

    fn ids(&self) -> Vec<i64> {
        self.seasons
            .values()
            .flatten()
            .map(|episode| episode.id)
            .collect()
    }

    fn announce(&self, events: &EventBus, series: &Series, release_title: &str) {
        for (&season, episodes) in &self.seasons {
            announce_episode_grab(events, series, season, episodes, release_title);
        }
    }
}

async fn span_coverage<F>(
    storage: &Storage,
    series_id: i64,
    release_title: &str,
    now: Timestamp,
    may_cover: F,
) -> Result<Option<SeasonCoverage>, StorageError>
where
    F: Fn(&Episode) -> bool + Send + Sync,
{
    match cider_parser::season_span_of(release_title) {
        None => Ok(None),
        Some(span) => {
            let numbers = storage.seasons().numbers(series_id).await?;
            let episodes = sibling_grab_coverage(storage, series_id, now, |episode| {
                may_cover(episode)
                    && numbers
                        .number_of(episode.season_id)
                        .is_some_and(|season| span.covers(season))
            })
            .await?;
            Ok(Some(SeasonCoverage::by_season(&numbers, episodes)))
        }
    }
}

// One grab recorded on every episode it covers is what each one's wanted gate reads, so a release naming several episodes is grabbed once.
async fn sibling_grab_coverage<F>(
    storage: &Storage,
    series_id: i64,
    now: Timestamp,
    covers: F,
) -> Result<Vec<Episode>, StorageError>
where
    F: Fn(&Episode) -> bool,
{
    let in_flight: HashSet<i64> = storage
        .episode_history()
        .open_grabbed_episode_ids(series_id)
        .await?
        .into_iter()
        .collect();
    let episodes = storage
        .episodes()
        .by_series_with_file_presence(series_id)
        .await?;
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    Ok(episodes
        .into_iter()
        .filter(|row| {
            covers(&row.episode)
                && cider_core::episode_is_wanted(
                    row.episode.monitored,
                    row.has_file,
                    air_dates.airing(row.episode.season_id, row.episode.aired_at),
                    now,
                )
                && !in_flight.contains(&row.episode.id)
        })
        .map(|row| row.episode)
        .collect())
}

async fn record_series_grab_coverage(
    storage: &Storage,
    covered: &[i64],
    grab_id: i64,
    release_title: &str,
    now: Timestamp,
) -> Result<(), cider_storage::StorageError> {
    let tier = cider_parser::parse(release_title).quality_tier();
    let quality = tier.is_classified().then_some(tier);
    for &episode_id in covered {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: Some(release_title.to_owned()),
                quality,
                error: None,
                grab_id: Some(grab_id),
                created_at: now,
            })
            .await?;
    }
    storage.seasons().reset_empty_search_cycles(covered).await
}

/// What the operator's pick of `release_title` covers of `series_id`, monitored
/// or not: every episode of each season a span names, of a whole-season pack's
/// season, or the episodes an `SxxEyy` title is, its episode title judged
/// against the series' episodes; `None` for a title that names no season and
/// reads no span.
pub(in crate::tv) async fn release_coverage(
    storage: &Storage,
    series_id: i64,
    release_title: &str,
) -> Result<Option<SeasonCoverage>, StorageError> {
    let parsed = cider_parser::parse(release_title);
    match (cider_parser::season_span_of(release_title), parsed.season) {
        (None, None) => Ok(None),
        (span, pack_season) => {
            let numbers = storage.seasons().numbers(series_id).await?;
            let episodes = storage.episodes().by_series(series_id).await?;
            let named = acquisition::episodes_named(
                release_title,
                &EpisodeIndex::of_series(&numbers, &episodes),
            );
            let covered = episodes
                .into_iter()
                .filter(|episode| {
                    numbers.number_of(episode.season_id).is_some_and(|season| {
                        match (span, &named) {
                            (Some(span), _) => span.covers(season),
                            (None, Some(named)) => {
                                named.season() == season
                                    && named.episodes().contains(&episode.number)
                            }
                            (None, None) => pack_season == Some(season),
                        }
                    })
                })
                .collect();
            Ok(Some(SeasonCoverage::by_season(&numbers, covered)))
        }
    }
}

// The claims on every episode `release_title` names but the `planned` ones, which
// the engine claimed, and the episodes another run is grabbing, left to that run.
// Taken before the grab's coverage reads the open grabs: a grab another run
// recorded before giving up its claim is then always read.
async fn claim_siblings<'storage>(
    storage: &'storage Storage,
    kind: &'static str,
    series_id: i64,
    release_title: &str,
    planned: &[i64],
) -> Result<(HashMap<i64, GrabClaim<'storage>>, HashSet<i64>), StorageError> {
    let named = release_coverage(storage, series_id, release_title).await?;
    let mut claims = HashMap::new();
    let mut left = HashSet::new();
    for id in named.iter().flat_map(SeasonCoverage::ids) {
        if !planned.contains(&id) {
            match storage.claim_grab(kind, &[id]) {
                Some(claim) => {
                    claims.insert(id, claim);
                }
                None => {
                    left.insert(id);
                }
            }
        }
    }
    Ok((claims, left))
}

struct TvAcquisition<'a> {
    storage: &'a Storage,
    adapter_cache: &'a AdapterCache,
    events: &'a EventBus,
    router: Arc<dyn ClientRouter>,
    // The enabled TV indexers, loaded once per tick — the strategy holds them so the engine's per-scope `search` reuses the one list rather than re-querying per series.
    indexers: Vec<IndexerRecord>,
    // Each season the series being walked has searched: how its searches
    // together weigh on its empty count, `None` once one neither found nothing
    // nor found no source. The end of the series' visit weighs them.
    season_searches: Mutex<HashMap<i64, Option<SearchCycle>>>,
    // The episodes the latest grab's release names that another run was
    // grabbing: a failure of that grab is not theirs. Shared with the grab's
    // own task, which outlives the call that started it.
    left_to_other_runs: Arc<Mutex<HashSet<i64>>>,
}

impl<'a> TvAcquisition<'a> {
    async fn new(
        storage: &'a Storage,
        adapter_cache: &'a AdapterCache,
        events: &'a EventBus,
        router: Arc<dyn ClientRouter>,
    ) -> Result<Self, ImportError> {
        let indexers = query::search_sources(storage, &SearchCategories::TV).await?;
        Ok(Self {
            storage,
            adapter_cache,
            events,
            router,
            indexers,
            season_searches: Mutex::new(HashMap::new()),
            left_to_other_runs: Arc::default(),
        })
    }

    // Each leg names the indexer explicitly, which bypasses the search's own skip.
    async fn dialable_indexers(&self) -> Result<Vec<&IndexerRecord>, SearchServiceError> {
        let now = Timestamp::now().as_second();
        let benched: HashSet<i64> = self
            .storage
            .indexers()
            .list()
            .await?
            .into_iter()
            .filter(|record| record.sits_out_default_search(now))
            .map(|record| record.id)
            .collect();
        Ok(self
            .indexers
            .iter()
            .filter(|indexer| !benched.contains(&indexer.id))
            .collect())
    }

    async fn search_pack_across_indexers(
        &self,
        query: &AcquisitionQuery,
        series: &Series,
        season: u16,
        covered: &[Episode],
        profile: &QualityProfile,
        deadline: Option<std::time::Duration>,
    ) -> Result<Diagnosed<Vec<ReleaseView>>, ImportError> {
        let started = std::time::Instant::now();
        let target = TvMatch::SeasonPack {
            series: series.titled(),
            season,
        };
        let mut indexers = self
            .dialable_indexers()
            .await
            .map_err(acquire::map_search_error)?;
        if self
            .router
            .accepts_any(ReleaseUrlKind::NzbFile)
            .await
            .map_err(acquire::map_search_error)?
        {
            indexers.sort_by_key(|indexer| indexer.kind.protocol().tie_order());
        }
        let mut packs = Vec::new();
        let mut unmatched = Vec::new();
        let mut failures = IndexerFailures::default();
        for indexer in indexers {
            let left = deadline.map(|limit| limit.saturating_sub(started.elapsed()));
            if left.is_some_and(|left| left.is_zero()) {
                break;
            }
            let filter = [indexer.name.clone()];
            let service =
                SearchService::new(self.storage, self.adapter_cache.clone()).with_budget(left);
            match search_season_pack(&service, query, series, season, covered, profile, &filter)
                .await
            {
                Ok(found) => {
                    unmatched.extend(found.unmatched);
                    failures = failures.merge(found.failures);
                    let unserviceable = query::Unserviceable::among(&found.value, |kind| {
                        self.router.accepts_any(kind)
                    })
                    .await
                    .map_err(acquire::map_search_error)?;
                    let holds_the_pack = query::pick(&found.value, |release| {
                        target.accepts_release(release) && !unserviceable.refuses(release)
                    })
                    .is_some();
                    packs.extend(found.value);
                    if holds_the_pack {
                        return Ok(Diagnosed {
                            value: packs,
                            unmatched,
                            failures,
                        });
                    }
                }
                Err(err) if err.is_indexer_fault() => {
                    tracing::warn!(
                        series_id = series.id,
                        season,
                        indexer = %indexer.name,
                        error = %err,
                        "tv rss sync season-pack search failed for an indexer; isolating",
                    );
                }
                Err(err) => return Err(acquire::map_search_error(err)),
            }
        }
        Ok(Diagnosed {
            value: packs,
            unmatched,
            failures,
        })
    }

    async fn search_episode_across_indexers(
        &self,
        query: &AcquisitionQuery,
        target: &SearchTarget,
        profile: &QualityProfile,
        deadline: Option<std::time::Duration>,
    ) -> Result<Diagnosed<Vec<ReleaseView>>, SearchServiceError> {
        let started = std::time::Instant::now();
        let indexers: Vec<String> = self
            .dialable_indexers()
            .await?
            .into_iter()
            .map(|indexer| indexer.name.clone())
            .collect();
        // An empty name filter is the whole default fan-out, not none of it.
        if indexers.is_empty() {
            return Ok(Diagnosed {
                value: Vec::new(),
                unmatched: Vec::new(),
                failures: IndexerFailures::default(),
            });
        }
        let left = deadline.map(|limit| limit.saturating_sub(started.elapsed()));
        let found = SearchService::new(self.storage, self.adapter_cache.clone())
            .with_budget(left)
            .search_targeted_diagnosed(
                &query.text,
                &query.categories,
                &indexers,
                profile.clone(),
                target.clone(),
            )
            .await?;
        Ok(Diagnosed {
            value: found.kept,
            unmatched: found.unmatched,
            failures: found.failures,
        })
    }

    async fn plan_missing(
        &self,
        scope: &Series,
        now: Timestamp,
    ) -> Result<Vec<TvSub>, ImportError> {
        let Some(inputs) = load_sync_inputs(self.storage, scope, now).await? else {
            return Ok(Vec::new());
        };
        let packs = inputs.pack_seasons(now);
        let spans = inputs.span_seasons(now);
        let index = Arc::new(inputs.episode_index());
        let SyncInputs {
            profile,
            missing,
            air_dates,
            seasons,
            ..
        } = inputs;
        let stamps = self.storage.episodes().last_searched(scope.id).await?;
        let owed = self
            .storage
            .grab_history()
            .retries_owed(RetryScope::Series(scope.id), now)
            .await?;
        let searched = |episode: &Episode| SearchedItem {
            last_search_at: stamps.get(&episode.id).copied(),
            sought: Sought::Missing {
                since: air_dates
                    .airing(episode.season_id, episode.aired_at)
                    .missing_since(scope.added_at),
            },
            owes_retry: owed.contains(&episode.id),
        };
        let series = Arc::new(scope.clone());
        let mut subs: Vec<TvSub> = Vec::new();
        // Packs BEFORE per-episode singles: a pack that grabs reserves its covered
        // episodes, so the later per-episode sub-scopes for them are reserved no-ops.
        for (season, covered) in packs {
            subs.push(TvSub::Pack {
                series: Arc::clone(&series),
                season,
                searched: covered.iter().map(searched).collect(),
                covered,
                profile: profile.clone(),
            });
        }
        // The span search after the packs: a pack of its season that grabbed
        // this tick has reserved its episodes, so the span search is left.
        if !spans.is_empty() {
            let seasons: Vec<u16> = spans.iter().map(|season| season.number).collect();
            let covered: Vec<Episode> = spans
                .into_iter()
                .flat_map(|season| season.missing)
                .collect();
            subs.push(TvSub::Span {
                series: Arc::clone(&series),
                seasons,
                searched: covered.iter().map(searched).collect(),
                covered,
                profile: profile.clone(),
            });
        }
        for episode in missing {
            let Some(season) = seasons.number_of(episode.season_id) else {
                continue;
            };
            subs.push(TvSub::Episode {
                series: Arc::clone(&series),
                index: Arc::clone(&index),
                searched: searched(&episode),
                episode,
                season,
                profile: profile.clone(),
            });
        }
        Ok(subs)
    }

    // One sub-scope per held episode, each searched for its better copy alone:
    // no season pack or span is built for a better copy.
    async fn plan_better_copies(
        &self,
        scope: &Series,
        now: Timestamp,
    ) -> Result<Vec<TvSub>, ImportError> {
        let Some(HeldEpisodes {
            profile,
            seasons,
            index,
            better,
        }) = load_better_copies(self.storage, scope, now).await?
        else {
            return Ok(Vec::new());
        };
        let stamps = self.storage.episodes().last_searched(scope.id).await?;
        let series = Arc::new(scope.clone());
        let index = Arc::new(index);
        let mut subs: Vec<TvSub> = Vec::new();
        for (episode, better) in better {
            let Some(season) = seasons.number_of(episode.season_id) else {
                continue;
            };
            let grabbed = self
                .storage
                .grab_history()
                .for_episode(episode.id)
                .await?
                .into_iter()
                .map(|grab| grab.release_id)
                .collect();
            subs.push(TvSub::Upgrade {
                series: Arc::clone(&series),
                index: Arc::clone(&index),
                // A held episode is owed no search at once, so a dead post on
                // its better copy's grab leaves it to its daily turn.
                searched: SearchedItem {
                    last_search_at: stamps.get(&episode.id).copied(),
                    sought: Sought::BetterCopy,
                    owes_retry: false,
                },
                episode,
                season,
                profile: profile.clone(),
                better,
                grabbed,
            });
        }
        Ok(subs)
    }
}

// One grabbable TV sub-scope: a season pack (planned first, covering the
// season's missing episodes), the series' span search (planned next), a
// single missing episode, or, on a visit of its own, a held episode's better
// copy.
#[derive(Clone)]
enum TvSub {
    // A season searched as one pack; `covered` is every missing episode the
    // one grab fans out onto.
    Pack {
        series: Arc<Series>,
        season: u16,
        covered: Vec<Episode>,
        profile: QualityProfile,
        searched: Vec<SearchedItem>,
    },
    // `covered` is the searched seasons' missing episodes; the grab covers
    // every still-wanted episode of every season the chosen release spans.
    Span {
        series: Arc<Series>,
        seasons: Vec<u16>,
        covered: Vec<Episode>,
        profile: QualityProfile,
        searched: Vec<SearchedItem>,
    },
    Episode {
        series: Arc<Series>,
        index: Arc<EpisodeIndex>,
        episode: Episode,
        season: u16,
        profile: QualityProfile,
        searched: SearchedItem,
    },
    // `grabbed` holds the release ids of every grab that covered the episode.
    Upgrade {
        series: Arc<Series>,
        index: Arc<EpisodeIndex>,
        episode: Episode,
        season: u16,
        profile: QualityProfile,
        better: BetterCopy,
        grabbed: HashSet<String>,
        searched: SearchedItem,
    },
}

impl TvSub {
    fn series(&self) -> &Series {
        match self {
            Self::Pack { series, .. }
            | Self::Span { series, .. }
            | Self::Episode { series, .. }
            | Self::Upgrade { series, .. } => series,
        }
    }

    fn query(&self) -> AcquisitionQuery {
        match self {
            Self::Pack { series, season, .. } => {
                season_pack_query(&series.title, *season, TvQueryForm::Loop)
            }
            Self::Span { series, .. } => acquisition::bare_query(&series.title),
            Self::Episode {
                series,
                episode,
                season,
                ..
            }
            | Self::Upgrade {
                series,
                episode,
                season,
                ..
            } => episode_query(&series.title, *season, episode.number, TvQueryForm::Loop),
        }
    }

    fn tv_match(&self) -> TvMatch<'_> {
        match self {
            Self::Pack { series, season, .. } => TvMatch::SeasonPack {
                series: series.titled(),
                season: *season,
            },
            Self::Span {
                series, seasons, ..
            } => TvMatch::Span {
                series: series.titled(),
                seasons,
            },
            Self::Episode {
                series,
                index,
                episode,
                season,
                ..
            }
            | Self::Upgrade {
                series,
                index,
                episode,
                season,
                ..
            } => TvMatch::Episode {
                series: series.titled(),
                index,
                season: *season,
                episode: episode.number,
            },
        }
    }
}

#[async_trait]
impl MediaAcquisition for TvAcquisition<'_> {
    type Scope = SeriesVisit;
    type SubScope = TvSub;

    fn loop_kind(&self) -> &'static str {
        super::LOOP_KIND
    }

    fn tick_cap(&self) -> Option<NonZeroUsize> {
        None
    }

    async fn asks_a_source(&self) -> Result<bool, ImportError> {
        Ok(!self.indexers.is_empty())
    }

    fn storage(&self) -> &Storage {
        self.storage
    }

    // Every series' missing episodes come before any better copy, so a
    // source's allowance goes to them first.
    async fn scopes(&self, _now: Timestamp) -> Result<Vec<SeriesVisit>, ImportError> {
        let monitored = self.storage.series().list_monitored().await?;
        Ok([Seeking::Missing, Seeking::BetterCopies]
            .into_iter()
            .flat_map(|seeking| {
                monitored.iter().map(move |series| SeriesVisit {
                    series: series.clone(),
                    seeking,
                })
            })
            .collect())
    }

    // Each held episode keeps its own daily turn, so the series' stamp holds no
    // better copy back.
    fn last_search_at(&self, scope: &SeriesVisit) -> Option<Timestamp> {
        match scope.seeking {
            Seeking::Missing => scope.series.last_search_at,
            Seeking::BetterCopies => None,
        }
    }

    // An episode holding a file is owed no search at once: a dead post on its
    // better copy's grab leaves it to its daily turn.
    async fn owes_retry(&self, scope: &SeriesVisit, now: Timestamp) -> Result<bool, ImportError> {
        if scope.seeking == Seeking::BetterCopies {
            return Ok(false);
        }
        let owed = self
            .storage
            .grab_history()
            .retries_owed(RetryScope::Series(scope.series.id), now)
            .await?;
        let mut file_less = false;
        for episode_id in owed {
            file_less = file_less
                || self
                    .storage
                    .episode_files()
                    .for_episode(episode_id)
                    .await?
                    .is_empty();
        }
        Ok(file_less)
    }

    async fn mark_searched(
        &self,
        scope: &SeriesVisit,
        turn: SearchTurn,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        let mut weighed: BTreeMap<SearchCycle, Vec<i64>> = BTreeMap::new();
        for (season_id, cycle) in self
            .season_searches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
        {
            if let Some(cycle) = cycle {
                weighed.entry(cycle).or_default().push(season_id);
            }
        }
        let series_id = scope.series.id;
        match (scope.seeking, turn) {
            (Seeking::Missing, SearchTurn::Scheduled) => {
                self.storage.series().mark_searched(series_id, now).await?;
            }
            // A stamp here would hold back the episodes this visit did not
            // search: those owed no search at once, or, after a better-copy
            // visit, one that aired since.
            (Seeking::Missing, SearchTurn::OutOfTurn) | (Seeking::BetterCopies, _) => {}
        }
        // The engine reads an error here as a failed `last_search_at` stamp, so
        // a failed count is logged as what it is.
        for (cycle, seasons) in weighed {
            if let Err(err) = self
                .storage
                .seasons()
                .note_search_cycle(&seasons, cycle)
                .await
            {
                tracing::warn!(series_id, seasons = ?seasons, error = %err, "tv acquisition could not count the series' empty season searches");
            }
        }
        Ok(())
    }

    fn searched_items(&self, sub: &TvSub, _now: Timestamp) -> Vec<SearchedItem> {
        match sub {
            TvSub::Pack { searched, .. } | TvSub::Span { searched, .. } => searched.clone(),
            TvSub::Episode { searched, .. } | TvSub::Upgrade { searched, .. } => vec![*searched],
        }
    }

    async fn mark_sub_searched(&self, sub: &TvSub, now: Timestamp) -> Result<(), ImportError> {
        self.storage
            .episodes()
            .mark_searched(&self.covered(sub), now)
            .await?;
        Ok(())
    }

    async fn plan(&self, scope: &SeriesVisit, now: Timestamp) -> Result<Vec<TvSub>, ImportError> {
        // No enabled TV indexer → nothing to search: an empty plan, so no episode
        // is ever considered and the tick's `considered` stays 0.
        if self.indexers.is_empty() {
            return Ok(Vec::new());
        }
        match scope.seeking {
            Seeking::Missing => self.plan_missing(&scope.series, now).await,
            Seeking::BetterCopies => self.plan_better_copies(&scope.series, now).await,
        }
    }

    fn covered(&self, sub: &TvSub) -> Vec<i64> {
        match sub {
            TvSub::Pack { covered, .. } | TvSub::Span { covered, .. } => {
                covered.iter().map(|episode| episode.id).collect()
            }
            TvSub::Episode { episode, .. } | TvSub::Upgrade { episode, .. } => vec![episode.id],
        }
    }

    fn target_label(&self, sub: &TvSub) -> String {
        match sub {
            TvSub::Pack { series, season, .. } => {
                format!(
                    "{} S{season:02} season pack (series #{})",
                    series.title, series.id
                )
            }
            TvSub::Span {
                series, seasons, ..
            } => {
                let seasons: Vec<String> = seasons
                    .iter()
                    .map(|season| format!("S{season:02}"))
                    .collect();
                format!(
                    "{} {} season span (series #{})",
                    series.title,
                    seasons.join(" "),
                    series.id
                )
            }
            TvSub::Episode {
                series,
                episode,
                season,
                ..
            } => format!(
                "{} S{season:02}E{:02} (series #{})",
                series.title, episode.number, series.id
            ),
            TvSub::Upgrade {
                series,
                episode,
                season,
                ..
            } => format!(
                "{} S{season:02}E{:02} better copy (series #{})",
                series.title, episode.number, series.id
            ),
        }
    }

    fn match_policy(&self, _sub: &TvSub) -> MatchPolicy {
        // Every pass post-filters: an indexer answers the targeted `SxxEyy` / `Sxx`
        // query, and the span pass's bare title, with every show whose name
        // carries the searched words, so a candidate must be a release of the
        // series naming the episode, for a pack a whole-season pack, or for the
        // span pass a span holding a searched season, before it is grabbed.
        MatchPolicy::RetainByMatches
    }

    fn matches(&self, sub: &TvSub, candidate: Candidate<'_>) -> bool {
        matches(&sub.tv_match(), candidate)
    }

    // A better copy's search never grabs a release the episode was grabbed with
    // before, whatever became of that grab.
    fn already_judged(&self, sub: &TvSub, release: &ReleaseView) -> bool {
        match sub {
            TvSub::Upgrade { grabbed, .. } => grabbed.contains(&release.release_id),
            TvSub::Pack { .. } | TvSub::Span { .. } | TvSub::Episode { .. } => false,
        }
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, ImportError> {
        self.router
            .accepts_any(kind)
            .await
            .map_err(acquire::map_search_error)
    }

    async fn is_wanted(&self, sub: &TvSub, now: Timestamp) -> Result<bool, ImportError> {
        // Re-read through the planner's own predicates, not a plan-time snapshot:
        // asked again right before the grab, so a season or episode unmonitored,
        // filed or grabbed during its search (an earlier sub-scope of this tick
        // included) is left. A better copy is wanted while that same copy is
        // still sought: a file that landed or a grab that started leaves it.
        let series = sub.series();
        Ok(match sub {
            TvSub::Upgrade {
                episode, better, ..
            } => load_better_copies(self.storage, series, now)
                .await?
                .is_some_and(|held| held.seeks(episode.id, better)),
            TvSub::Pack { season, .. } => load_sync_inputs(self.storage, series, now)
                .await?
                .is_some_and(|inputs| {
                    inputs
                        .pack_seasons(now)
                        .iter()
                        .any(|(number, _)| number == season)
                }),
            TvSub::Span { seasons, .. } => load_sync_inputs(self.storage, series, now)
                .await?
                .is_some_and(|inputs| {
                    inputs
                        .span_seasons(now)
                        .iter()
                        .any(|season| seasons.contains(&season.number))
                }),
            TvSub::Episode { episode, .. } => load_sync_inputs(self.storage, series, now)
                .await?
                .is_some_and(|inputs| inputs.wants_episode(episode.id)),
        })
    }

    async fn failure_history(&self, sub: &TvSub) -> Result<ConsecutiveFailures, ImportError> {
        match sub {
            // A single episode reads its own consecutive-failure streak.
            TvSub::Episode { episode, .. } | TvSub::Upgrade { episode, .. } => self
                .storage
                .episode_history()
                .consecutive_failures(episode.id)
                .await
                .map_err(ImportError::from),
            // A season pack, and the span search, aggregate over their covered
            // episodes: the strongest backoff wins (max count, latest failure).
            // A pack covers only the season's missing episodes, which fail
            // together, so this damps a chronically-failing season while still
            // letting a non-failing individual episode fall through to its own
            // per-episode sub-scope.
            TvSub::Pack { covered, .. } | TvSub::Span { covered, .. } => {
                let mut aggregate = ConsecutiveFailures::none();
                for episode in covered {
                    let streak = self
                        .storage
                        .episode_history()
                        .consecutive_failures(episode.id)
                        .await?;
                    aggregate = aggregate.worst(streak);
                }
                Ok(aggregate)
            }
        }
    }

    async fn search(
        &self,
        sub: &TvSub,
        deadline: Option<std::time::Duration>,
        _now: Timestamp,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        // Under a `deadline` — search-missing's share of its aggregate budget —
        // every indexer is cut at what is left of it, keeping what the indexers
        // that answered returned. The loop passes none and keeps only the
        // per-indexer cap.
        let query = sub.query();
        let found = match sub {
            TvSub::Pack {
                series,
                season,
                covered,
                profile,
                ..
            } => {
                self.search_pack_across_indexers(
                    &query, series, *season, covered, profile, deadline,
                )
                .await?
            }
            TvSub::Span {
                series,
                covered,
                profile,
                ..
            } => self
                .search_episode_across_indexers(
                    &query,
                    &season_target(series, covered),
                    profile,
                    deadline,
                )
                .await
                .map_err(acquire::map_search_error)?,
            TvSub::Episode {
                series,
                episode,
                profile,
                ..
            }
            | TvSub::Upgrade {
                series,
                episode,
                profile,
                ..
            } => self
                .search_episode_across_indexers(
                    &query,
                    &episode_target(series, episode),
                    profile,
                    deadline,
                )
                .await
                .map_err(acquire::map_search_error)?,
        };
        // Each leg names its indexers, so the sources it left out are read here.
        let sat_out = SearchService::new(self.storage, self.adapter_cache.clone())
            .sitting_out(&SearchCategories::TV.set())
            .await
            .map_err(acquire::map_search_error)?;
        // A better copy's search keeps only the releases ranked above the held
        // files.
        let value = match sub {
            TvSub::Upgrade { better, .. } => PlanOutcome::admitted_by(better, found.value),
            TvSub::Pack { .. } | TvSub::Span { .. } | TvSub::Episode { .. } => {
                PlanOutcome::Releases(found.value)
            }
        };
        Ok(Diagnosed {
            value,
            unmatched: found.unmatched,
            failures: found.failures.merge(sat_out),
        })
    }

    async fn record_grab(
        &self,
        sub: &TvSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        let storage = self.storage.clone();
        let events = self.events.clone();
        let adapter_cache = self.adapter_cache.clone();
        let router = Arc::clone(&self.router);
        let kind = self.loop_kind();
        let planned = self.covered(sub);
        let left_to_other_runs = Arc::clone(&self.left_to_other_runs);
        let sub = sub.clone();
        let release = release.clone();
        acquire::run_detached(async move {
            let series_id = sub.series().id;
            let (mut claims, left) =
                claim_siblings(&storage, kind, series_id, &release.title, &planned).await?;
            *left_to_other_runs
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = left;
            // A span covers every season it names whichever pass takes it, so no later pass grabs it again for one of them.
            let spanned = span_coverage(&storage, series_id, &release.title, now, |episode| {
                planned.contains(&episode.id) || claims.contains_key(&episode.id)
            })
            .await?;
            let (series, coverage) = match (sub, spanned) {
                (
                    TvSub::Pack { series, .. }
                    | TvSub::Span { series, .. }
                    | TvSub::Episode { series, .. },
                    Some(coverage),
                ) => (series, coverage),
                (
                    TvSub::Pack {
                        series,
                        season,
                        covered,
                        ..
                    },
                    None,
                ) => (series, SeasonCoverage::one(season, covered)),
                (
                    TvSub::Episode {
                        series,
                        episode,
                        season,
                        ..
                    },
                    None,
                )
                | (
                    TvSub::Upgrade {
                        series,
                        episode,
                        season,
                        ..
                    },
                    _,
                ) => {
                    let coverage = episode_coverage(
                        &storage,
                        &series,
                        episode,
                        season,
                        &release,
                        now,
                        |sibling| claims.contains_key(&sibling.id),
                    )
                    .await?;
                    (series, coverage)
                }
                (TvSub::Span { .. }, None) => {
                    unreachable!("invariant: the span pass accepts only a release reading a span")
                }
            };
            let covered = coverage.ids();
            claims.retain(|id, _claim| covered.contains(id));
            let grabbed = grab_series_release(
                &storage,
                &events,
                &adapter_cache,
                router.as_ref(),
                &series,
                &GrabRelease::from(&release),
                GrabbedBy::Cider,
                now,
                Some(coverage),
            )
            .await
            .map(drop);
            drop(claims);
            grabbed
        })
        .await
    }

    async fn record_grab_failure(
        &self,
        sub: &TvSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        // Mirror the reconciler's series arm (`record_child_failures`): one
        // `Failed` episode_history row per episode at `now`, so each episode's
        // `consecutive_failures` (and the pack's aggregate over them) damps the
        // target via the backoff. For a release reading a season span they go to
        // the episodes its grab covered: every still-wanted one with no open
        // grab of each season it spans, but those left to another run. For any
        // other they go to the search's own episodes alone, also when the grab
        // would have covered a sibling the release names.
        let failed = match sub {
            TvSub::Upgrade { .. } => self.covered(sub),
            TvSub::Pack { .. } | TvSub::Span { .. } | TvSub::Episode { .. } => {
                let left = self
                    .left_to_other_runs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                span_coverage(
                    self.storage,
                    sub.series().id,
                    &release.title,
                    now,
                    |episode| !left.contains(&episode.id),
                )
                .await?
                .map_or_else(|| self.covered(sub), |coverage| coverage.ids())
            }
        };
        for episode_id in failed {
            self.storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Failed,
                    release_title: Some(release.title.clone()),
                    quality: None,
                    error: Some("grab failed before it could be recorded".to_owned()),
                    grab_id: None,
                    created_at: now,
                })
                .await?;
        }
        Ok(())
    }

    async fn record_copy_refusal(
        &self,
        sub: &TvSub,
        release: &ReleaseView,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        crate::acquire::shared::refuse_copy(
            self.storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: sub.series().id,
            },
            release,
            reason,
            now,
        )
        .await
    }

    async fn record_search_outcome(
        &self,
        sub: &TvSub,
        end: &SearchEnd,
        at: Timestamp,
    ) -> Result<(), ImportError> {
        let season_ids: BTreeSet<i64> = match sub {
            TvSub::Pack { covered, .. } | TvSub::Span { covered, .. } => {
                covered.iter().map(|episode| episode.season_id).collect()
            }
            TvSub::Episode { episode, .. } => BTreeSet::from([episode.season_id]),
            // A better copy's search counts no empty cycle for its season, which
            // weighs only the searches for its missing episodes.
            TvSub::Upgrade { .. } => BTreeSet::new(),
        };
        {
            let mut searches = self
                .season_searches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let cycle = end.cycle();
            for &season_id in &season_ids {
                searches
                    .entry(season_id)
                    .and_modify(|weighed| {
                        *weighed = weighed.zip(cycle).map(|(seen, this)| seen.and(this));
                    })
                    .or_insert(cycle);
            }
        }
        // A season pack's or span search's outcome is each of its seasons'; an
        // episode's panel reads the newer of its own and its season's.
        let subjects: Vec<ActivitySubject> = match sub {
            TvSub::Pack { .. } | TvSub::Span { .. } => season_ids
                .into_iter()
                .map(ActivitySubject::Season)
                .collect(),
            TvSub::Episode { episode, .. } | TvSub::Upgrade { episode, .. } => {
                vec![ActivitySubject::Episode(episode.id)]
            }
        };
        for subject in subjects {
            self.storage
                .activity_events()
                .record_search_outcome(subject, end, at)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod test;
