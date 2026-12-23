// cider has no RSS-feed method on the `Indexer` trait, so the feed is approximated through the existing search surface.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use cider_core::{
    BetterCopy, Episode, EpisodeFile, EpisodeHistoryKind, EpisodeIndex, GrabTargetKind, LeafWant,
    LibraryState, QualityProfile, SEASON_PACK_MIN_EPISODES, SPAN_FALLBACK_EMPTY_CYCLES, SearchTurn,
    SearchedItem, SeasonAirDates, SeasonNumbers, Series, Sought,
};
use cider_download::{FileSelection, ReleaseUrlKind};
use cider_events::{EpisodeGrabbed, Event, EventBus};
use cider_import::settle::fingerprint::Program;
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
use crate::acquire::shared::HeldLengths;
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
    lengths: Option<&Program>,
    series: &Series,
    now: Timestamp,
) -> cider_api::SearchMissingSummary {
    let strategy = match TvAcquisition::new(storage, adapter_cache, events, router).await {
        Ok(strategy) => strategy.measured_by(lengths),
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
                collaborators.lengths(),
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
    lengths: Option<&Program>,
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
        Ok(None) => Some(
            rss_sync_once(
                storage,
                adapter_cache,
                events,
                clients,
                lengths,
                min_recheck,
                clock,
            )
            .await,
        ),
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
    lengths: Option<&Program>,
    min_recheck: SignedDuration,
    clock: C,
) -> TickMetrics
where
    C: Fn() -> Timestamp + Send + Sync,
{
    let strategy = match TvAcquisition::new(storage, adapter_cache, events, router).await {
        Ok(strategy) => strategy.measured_by(lengths),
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
    lengths: HeldLengths<'a>,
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
            lengths: HeldLengths::new(None),
        })
    }

    fn measured_by(mut self, program: Option<&'a Program>) -> Self {
        self.lengths = HeldLengths::new(program);
        self
    }

    async fn could_judge_a_better_copy(
        &self,
        sub: &TvSub,
        episode_id: i64,
    ) -> Result<bool, ImportError> {
        let held: Vec<EpisodeFile> = self
            .storage
            .episode_files()
            .held_by_episodes(&[episode_id])
            .await?
            .into_iter()
            .map(|held| held.file)
            .collect();
        Ok(self
            .lengths
            .could_judge_a_better_copy(
                self.loop_kind(),
                &self.target_label(sub),
                sub.profile(),
                &held,
            )
            .await)
    }

    // A release of one file for several episodes lands on each of them, so the
    // import refuses one naming a held episode whose file states no length.
    async fn judgeable(
        &self,
        sub: &TvSub,
        releases: Vec<ReleaseView>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        let own = self.covered(sub);
        let mut verdicts: HashMap<i64, bool> = HashMap::new();
        let mut judgeable = Vec::with_capacity(releases.len());
        for release in releases {
            let named = if cider_parser::parse(&release.title).episodes.len() < 2 {
                None
            } else {
                release_coverage(self.storage, sub.series().id, &release.title).await?
            };
            let mut could_judge = true;
            for id in named.iter().flat_map(SeasonCoverage::ids) {
                if own.contains(&id) {
                    continue;
                }
                let verdict = match verdicts.get(&id) {
                    Some(verdict) => *verdict,
                    None => self.could_judge_a_better_copy(sub, id).await?,
                };
                verdicts.insert(id, verdict);
                could_judge = could_judge && verdict;
            }
            if could_judge {
                judgeable.push(release);
            }
        }
        Ok(judgeable)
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

    const fn profile(&self) -> &QualityProfile {
        match self {
            Self::Pack { profile, .. }
            | Self::Span { profile, .. }
            | Self::Episode { profile, .. }
            | Self::Upgrade { profile, .. } => profile,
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
            } => {
                load_better_copies(self.storage, series, now)
                    .await?
                    .is_some_and(|held| held.seeks(episode.id, better))
                    && self.could_judge_a_better_copy(sub, episode.id).await?
            }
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
        let candidates = found.value.len();
        // A better copy's search keeps only the releases ranked above the held
        // files.
        let value = match sub {
            TvSub::Upgrade { better, .. } => {
                PlanOutcome::admitted_by(better, self.judgeable(sub, found.value).await?)
            }
            TvSub::Episode { .. } => PlanOutcome::Releases(self.judgeable(sub, found.value).await?),
            TvSub::Pack { .. } | TvSub::Span { .. } => PlanOutcome::Releases(found.value),
        };
        let value = match value {
            PlanOutcome::Releases(left) if left.is_empty() && 0 < candidates => {
                PlanOutcome::NoneAcceptable { candidates }
            }
            value => value,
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use jiff::fmt::rfc2822;
    use jiff::tz::TimeZone;
    use jiff::{SignedDuration, Timestamp};

    use cider_api::acquisition_routes::view::{
        AcquisitionGate, AcquisitionStatusView, AcquisitionVerdict,
    };
    use cider_core::{
        Episode, EpisodeHistoryKind, GrabStatus, GrabTargetKind, IndexerAuth, Language,
        LanguageCode, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseProtocol,
        SearchTurn, SearchedItem, Series, SeriesAlias, SeriesStatus, Sought, TitledSeries,
        TrackerKind, TvdbId,
    };
    use cider_download::{
        DownloadClientAuthKind, DownloadClientKind, FileSelection, ReleaseUrl, ReleaseUrlKind,
        WantedFiles,
    };
    use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
    use cider_search::{
        AdapterCache, ReleaseView, ReleaseViewParts, ScoreView, SearchServiceError,
    };
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, AliasWrite, EpisodeUpdate, GrabTarget, GrabbedBy, Judge,
        NewDownloadClient, NewEpisode, NewGrab, NewIndexer, NewSeason, NewSeries, ProbeReport,
        ProbeVerdict, Prober, SearchCycle, SearchEnd, SeriesFilter, SourceCause, SourceNames,
        Storage, StorageError, TargetSearchOutcome,
    };
    use cider_test_support::FakeDownloadClient;
    use cider_test_support::file_grab_link::{FileTable, file_grab_links};
    use cider_test_support::mocks::{
        EMPTY_FEED, FeedItem, failing_newznab_mock, feed, mount_search, torznab_item,
        tv_newznab_mock,
    };
    use serde::Deserialize;
    use serde_json::Value;
    use tempfile::TempDir;
    use url::Url;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use cider_import::settle::fingerprint::Program;
    use cider_test_support::media_files::{LENGTH_CHILD, LengthAnswer};

    use super::{
        HeldLengths, SeasonCoverage, Seeking, SeriesVisit, TvAcquisition, TvMatch, TvSub,
        episode_target, grab_series_release, season_target,
    };
    use crate::acquire::shared::test::{
        ALWAYS_BLOCKED_CLIENT_URL, Held, SOULSEEK_URL, held_response, qbit_adds, recorded_clients,
        seed_client,
    };
    use crate::acquire::strategy::{Candidate, MediaAcquisition as _, PlanOutcome, TickMetrics};
    use crate::acquire::test_support::{dialling_cache, no_throttle, quiet_bus};
    use crate::acquire::{ClientList, ClientRouter};
    use crate::reconcile::dead_post::{self, DeadPosts};
    use cider_search::{GrabRelease, RoutedClient};
    use cider_storage::ConsecutiveFailures;

    // The ticks as the loop runs them, held files asked through the stand-in.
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
        let lengths = Program::new(LENGTH_CHILD.into());
        super::rss_sync_once(
            storage,
            adapter_cache,
            events,
            router,
            Some(&lengths),
            min_recheck,
            clock,
        )
        .await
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
        super::rss_sync_tick(storage, adapter_cache, events, None, min_recheck, clock).await
    }

    const SERIES_TITLE: &str = "Breaking Bad";
    // A 1080p WEB-DL release title that parses to `QualityTier::WebDl1080p`, inside the seeded HD profile's allowed set.
    const RELEASE_TITLE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-FLUX";
    const RELEASE_MAGNET: &str = "magnet:?xt=urn:btih:bb03e07deadbeefcafef00dba5eba11feedfaced";
    const SEASON_PACK_TITLE: &str = "Breaking.Bad.S03.1080p.WEB-DL.x264-FLUX";
    const OTHER_MAGNET: &str = "magnet:?xt=urn:btih:0therdeadbeefcafef00dba5eba11feedfacedd";
    const UHD_EPISODE: &str = "Breaking.Bad.S03E07.2160p.WEB-DL.x265-FLUX";
    const UHD_MAGNET: &str = "magnet:?xt=urn:btih:4c03e07deadbeefcafef00dba5eba11feedface0";
    const UHD_OTHER_EPISODE: &str = "Breaking.Bad.S03E07.2160p.WEB-DL.x265-NTB";
    const UHD_OTHER_MAGNET: &str = "magnet:?xt=urn:btih:5c03e07deadbeefcafef00dba5eba11feedface1";
    const HOUR: i64 = 3_600;
    const DAY: i64 = 24 * HOUR;
    // Bounded so each case's own storage pool and mock server stay within the fd limit.
    const IDENTITY_CASES_IN_FLIGHT: usize = 16;

    struct PackTick {
        episodes: Vec<i64>,
        enqueued: usize,
    }

    fn titled_episode(number: u16, title: Option<&str>) -> cider_core::Episode {
        cider_core::Episode {
            id: i64::from(number),
            series_id: 1,
            season_id: 1,
            number,
            absolute_number: None,
            title: title.map(str::to_owned),
            aired_at: None,
            monitored: true,
        }
    }

    fn missing_visit(series: &Series) -> SeriesVisit {
        SeriesVisit {
            series: series.clone(),
            seeking: Seeking::Missing,
        }
    }

    fn bare_series(title: &str) -> cider_core::Series {
        cider_core::Series {
            id: 1,
            tvdb_id: TvdbId::try_from(1_i64).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: title.to_owned(),
            original_title: None,
            original_language: None,
            year: None,
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: at(0),
            last_search_at: None,
            aliases: Vec::new(),
        }
    }

    #[test]
    fn a_season_search_exempts_every_covered_episode_title() {
        // The threading this branch exists for: without the episode titles the
        // scoring cliff reads `Show.S01E03.The.Trailer.Park.1080p.WEB` as a
        // trailer and drops a real episode.
        let series = bare_series("Show");
        let covered = vec![
            titled_episode(1, Some("Pilot")),
            titled_episode(2, None),
            titled_episode(3, Some("The Trailer Park")),
        ];
        assert_eq!(
            &cider_core::TargetTitles::new(["Show", "Pilot", "The Trailer Park"]),
            season_target(&series, &covered).titles(),
            "a titleless episode contributes nothing, the rest contribute their titles",
        );
    }

    #[test]
    fn an_episode_search_exempts_that_episodes_title() {
        let series = bare_series("Show");
        assert_eq!(
            &cider_core::TargetTitles::new(["Show", "The Trailer Park"]),
            episode_target(&series, &titled_episode(3, Some("The Trailer Park"))).titles(),
        );
        assert_eq!(
            &cider_core::TargetTitles::new(["Show"]),
            episode_target(&series, &titled_episode(4, None)).titles(),
            "a titleless episode leaves the series title alone as the exemption",
        );
    }

    fn hd_profile() -> QualityProfile {
        test_util::quality_profile(
            "HD",
            MediaType::Tv,
            &[
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            QualityTier::BluRay1080p,
        )
    }

    fn english_hd_profile() -> QualityProfile {
        QualityProfile {
            language: ProfileLanguage::Only(Language::English),
            ..hd_profile()
        }
    }

    async fn seed_series(storage: &Storage, tvdb: u32, episodes: &[u16]) -> Vec<i64> {
        seed_series_in(storage, tvdb, episodes, hd_profile(), None).await
    }

    async fn seed_series_in(
        storage: &Storage,
        tvdb: u32,
        episodes: &[u16],
        profile: QualityProfile,
        original_language: Option<LanguageCode>,
    ) -> Vec<i64> {
        let placement = Placement::seed(storage, &format!("/data/tv-{tvdb}"), profile).await;
        let series = storage
            .series()
            .create(&NewSeries {
                original_language,
                year: Some(2008),
                ..test_util::new_series(tvdb, SERIES_TITLE, placement)
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 3,
                monitored: true,
            })
            .await
            .expect("season");
        let mut episode_ids = Vec::new();
        for &number in episodes {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: Some(number),
                    title: Some(format!("Episode {number}")),
                    aired_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("episode");
            episode_ids.push(episode.id);
        }
        episode_ids
    }

    async fn seed_indexer(storage: &Storage, name: &str, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[5040],
            ))
            .await
            .expect("indexer");
    }

    async fn grabbed_rows(storage: &Storage, episode_id: i64) -> usize {
        storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Grabbed)
            .count()
    }

    // Acceptance: a tick with a fake indexer returning one result matching a
    // missing monitored episode → exactly one grab fires + a Grabbed row.
    #[tokio::test]
    async fn tick_grabs_a_missing_episode_and_records_grabbed_history() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.considered, "one missing episode considered");
        assert_eq!(1, metrics.grabbed, "exactly one grab fired");
        assert_eq!(0, metrics.errored, "no errors");
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
        assert_eq!(
            Some(RELEASE_TITLE.to_owned()),
            client.last_enqueued_title(),
            "the episode grab carries the release title to the client",
        );
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "one Grabbed history row for the episode",
        );
    }

    // Under an English profile, a series' own original language
    // passes the language cliff on the per-episode path.
    #[tokio::test]
    async fn the_loop_grabs_an_episode_release_in_the_series_original_language() {
        const KOREAN_EPISODE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.KOREAN.x264-FLUX";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series_in(
            &storage,
            81189,
            &[7],
            english_hd_profile(),
            LanguageCode::parse("ko"),
        )
        .await;
        let indexer = tv_newznab_mock(KOREAN_EPISODE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.grabbed, "the KOREAN episode release is grabbed");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "one Grabbed history row for the episode",
        );
    }

    // The season-pack path of the test above.
    #[tokio::test]
    async fn the_loop_grabs_a_season_pack_in_the_series_original_language() {
        const KOREAN_PACK: &str = "Breaking.Bad.S03.1080p.WEB-DL.KOREAN.x264-FLUX";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series_in(
            &storage,
            81189,
            &[1, 2, 3],
            english_hd_profile(),
            LanguageCode::parse("ko"),
        )
        .await;
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, KOREAN_PACK).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.grabbed, "the KOREAN season pack is grabbed once");
        assert_eq!(
            1,
            client.enqueued_count(),
            "exactly one enqueue for the pack"
        );
    }

    // Monitoring is leaf-owned, so a series whose only monitored row is
    // an episode — switched on under a season left off — is a monitored series,
    // and the loop walks it and grabs the episode.
    #[tokio::test]
    async fn the_loop_walks_a_series_whose_only_monitored_row_is_an_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        set_monitoring(&storage, &[(episodes[0], true)]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.considered, "the monitored episode is considered");
        assert_eq!(1, metrics.grabbed, "and grabbed");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "one Grabbed history row for the episode",
        );
    }

    // The walk itself — no tick metric tells "walked, nothing wanted" from "not
    // walked" — so this reads the loop's scope list.
    #[tokio::test]
    async fn the_loop_does_not_walk_a_series_with_no_monitored_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        set_monitoring(&storage, &[(episodes[0], false)]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        )
        .await
        .expect("the indexer list loads");

        let scopes = strategy.scopes(at(10_000)).await.expect("scopes");

        assert!(
            scopes.is_empty(),
            "an all-off series is not walked: {scopes:?}"
        );
    }

    // Its `btih` is no info-hash, so the grab adds it without asking qBittorrent for it first.
    const ROUTED_MAGNET: &str = "magnet:?xt=urn:btih:breakingbaddeadbeef";
    // A loopback Usenet client URL the tests' opted-in policy permits; no test dials it.
    const PERMITTED_USENET_CLIENT_URL: &str = "http://127.0.0.1:8085";

    async fn failed_rows(storage: &Storage, episode_id: i64) -> usize {
        storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Failed)
            .count()
    }

    async fn stored_tick(storage: &Storage, bus: &EventBus) -> Option<TickMetrics> {
        rss_sync_tick(storage, &dialling_cache(), bus, no_throttle(), || {
            at(10_000)
        })
        .await
    }

    #[tokio::test]
    async fn an_episode_grab_routes_past_a_lower_id_soulseek_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        assert_eq!(
            1,
            seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
            "Soulseek is client 1",
        );
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        assert_eq!(
            2,
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
            "qBittorrent is client 2",
        );

        let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the episode was grabbed",
        );
        assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the magnet");
        assert_eq!(
            vec![2],
            recorded_clients(&storage).await,
            "the grab is recorded against qBittorrent, not the lower-id Soulseek client",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_pack_grab_records_the_routed_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let indexer = ranked_season_pack_query_indexer(
            SERIES_TITLE,
            3,
            &[(SEASON_PACK_TITLE, ROUTED_MAGNET)],
        )
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        assert_eq!(
            1,
            seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
            "Soulseek is client 1",
        );
        let qbit =
            cider_test_support::mocks::qbittorrent_mock("cider", SEASON_PACK_TITLE, "/dl").await;
        assert_eq!(
            2,
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
            "qBittorrent is client 2",
        );

        let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the pack was grabbed once",
        );
        assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the pack");
        assert_eq!(
            vec![2],
            recorded_clients(&storage).await,
            "the pack's grab is recorded against qBittorrent",
        );
        for episode_id in &episodes {
            assert_eq!(
                1,
                grabbed_rows(&storage, *episode_id).await,
                "every covered episode links the one pack grab",
            );
        }
        storage.close().await;
    }

    async fn seed_usenet_indexer(storage: &Storage, name: &str, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Newznab,
                &format!("{}/api", server.uri()),
                &[5040],
            ))
            .await
            .expect("indexer");
    }

    async fn nzb_host() -> (MockServer, String) {
        let host = MockServer::start().await;
        Mock::given(wiremock::matchers::path("/getnzb/pack.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                    .as_slice(),
                "application/x-nzb",
            ))
            .mount(&host)
            .await;
        let link = format!("{}/getnzb/pack.nzb", host.uri());
        (host, link)
    }

    // The pack pass stops at the first indexer holding the series' pack; an NZB
    // pack no client takes is not that, so the pass goes on to the torrent
    // indexer behind it rather than handing the engine a pack it must pass over.
    #[tokio::test]
    async fn the_season_pack_pass_skips_usenet_packs_without_a_usenet_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let (_nzb_host, nzb) = nzb_host().await;
        let usenet =
            ranked_season_pack_query_indexer(SERIES_TITLE, 3, &[(SEASON_PACK_TITLE, &nzb)]).await;
        seed_usenet_indexer(&storage, "usenet", &usenet).await;
        let torrents = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "torrents", &torrents).await;
        let qbit = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, qbit.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                Some(RELEASE_MAGNET.to_owned()),
                vec![episodes],
            ),
            (
                metrics,
                qbit.last_enqueued_url(),
                coverage_by_grab(&storage).await,
            ),
            "the torrent pack is grabbed for the whole season",
        );
        storage.close().await;
    }

    // A client router whose rows cannot be read, except that it answers `readable` as taken by no client.
    struct UnreadableClients {
        readable: Option<ReleaseUrlKind>,
    }

    fn unreadable() -> SearchServiceError {
        SearchServiceError::Storage(StorageError::PoolInit(
            "the client rows cannot be read".to_owned(),
        ))
    }

    #[async_trait]
    impl ClientRouter for UnreadableClients {
        async fn route(
            &self,
            _release_url: &ReleaseUrl,
        ) -> Result<RoutedClient, SearchServiceError> {
            Err(unreadable())
        }

        async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
            if self.readable == Some(kind) {
                Ok(false)
            } else {
                Err(unreadable())
            }
        }
    }

    async fn pack_tick_with(
        router: UnreadableClients,
    ) -> (TickMetrics, Option<cider_storage::TargetSearchOutcome>) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2, 3]).await;
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let season_id = storage.episodes().by_series(1).await.expect("episodes")[0].season_id;

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(router),
            no_throttle(),
            || at(10_000),
        )
        .await;
        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[cider_storage::ActivitySubject::Season(season_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        storage.close().await;
        (metrics, outcome)
    }

    // The pack pass reads the clients to order the indexers before asking any;
    // when they cannot be read the pack searches nothing and reads as a search
    // error, while each episode, which its search finds nothing for, is
    // rejected as before.
    #[tokio::test]
    async fn a_season_pack_search_whose_clients_cannot_be_read_is_a_search_error() {
        assert_eq!(
            (
                TickMetrics {
                    considered: 4,
                    rejected: 3,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(cider_storage::TargetSearchOutcome::SearchError),
            ),
            pack_tick_with(UnreadableClients { readable: None }).await,
        );
    }

    // The pack pass reads the clients again to tell which packs one takes; a
    // failure there is a search error too, and nothing is grabbed.
    #[tokio::test]
    async fn a_season_pack_search_whose_clients_fail_on_its_packs_is_a_search_error() {
        assert_eq!(
            (
                TickMetrics {
                    considered: 4,
                    rejected: 3,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(cider_storage::TargetSearchOutcome::SearchError),
            ),
            pack_tick_with(UnreadableClients {
                readable: Some(ReleaseUrlKind::NzbFile),
            })
            .await,
        );
    }

    // With a Usenet client enabled the pack pass asks the Usenet indexers
    // first, so a season the Usenet indexer holds is grabbed from it, and the
    // torrent indexer is not asked at all.
    #[tokio::test]
    async fn the_season_pack_pass_asks_usenet_indexers_first_with_a_usenet_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2, 3]).await;
        let torrents = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "torrents", &torrents).await;
        let (_nzb_host, nzb) = nzb_host().await;
        let usenet =
            ranked_season_pack_query_indexer(SERIES_TITLE, 3, &[(SEASON_PACK_TITLE, &nzb)]).await;
        seed_usenet_indexer(&storage, "usenet", &usenet).await;
        let qbit = FakeDownloadClient::new();
        let sab = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            torrent_and_usenet_clients(&qbit, &sab),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (0, Some(nzb), 0),
            (
                qbit.enqueued_count(),
                sab.last_enqueued_url(),
                torrents
                    .received_requests()
                    .await
                    .expect("request recording")
                    .len(),
            ),
            "the Usenet indexer's pack is grabbed and the torrent indexer is never asked",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_loop_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

        let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                vec![qbit_id],
            ),
            (metrics, recorded_clients(&storage).await),
            "the episode grab passes over the blocked client and lands on the next qBittorrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_release_only_a_blocked_client_takes_is_passed_over_as_no_capable_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("sab-key".to_owned()),
                ..test_util::new_download_client(
                    "sab",
                    DownloadClientKind::Sabnzbd,
                    PERMITTED_USENET_CLIENT_URL,
                )
            })
            .await
            .expect("store the permitted SABnzbd");

        let metrics = stored_tick(&storage, &bus)
            .await
            .expect("a permitted client still takes episode releases, so the tick runs");

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    rejected: 1,
                    ..TickMetrics::default()
                },
                Vec::<i64>::new(),
                Some(TargetSearchOutcome::NoCapableClient { candidates: 1 }),
                0,
            ),
            (
                metrics,
                recorded_clients(&storage).await,
                storage
                    .activity_events()
                    .latest_search_outcome(&[ActivitySubject::Episode(episodes[0])])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome),
                failed_rows(&storage, episodes[0]).await,
            ),
            "the magnet no permitted client takes is passed over: no grab, no Failed row",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_loop_passes_over_a_newznab_release_with_no_usenet_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let link_host = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                b"<?xml version=\"1.0\"?><nzb></nzb>".as_slice(),
                "application/x-nzb",
            ))
            .expect(0)
            .mount(&link_host)
            .await;
        let link = format!(
            "http://localhost:{}/getnzb/1.nzb",
            link_host.address().port()
        );
        let indexer = tv_newznab_mock(RELEASE_TITLE, &link).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Newznab,
                &format!("{}/api", indexer.uri()),
                &[5040],
            ))
            .await
            .expect("indexer");
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

        let metrics = stored_tick(&storage, &bus).await.expect("the tick runs");

        assert_eq!(
            TickMetrics {
                considered: 1,
                rejected: 1,
                ..TickMetrics::default()
            },
            metrics,
            "the Usenet release no client takes is passed over, not grabbed",
        );
        assert_eq!(
            0,
            qbit_adds(&qbit).await,
            "qBittorrent is never handed the NZB"
        );
        assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
        assert_eq!(
            (
                Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
                0
            ),
            (
                storage
                    .activity_events()
                    .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome),
                failed_rows(&storage, episodes[0]).await,
            ),
            "the search records that no client could take what it found, and no failure",
        );
        // `link_host`'s `expect(0)` verifies on drop: the NZB was never fetched.
        storage.close().await;
    }

    // A permitted Soulseek client takes no episode release, so it leaves the
    // tick nowhere to send one: the tick is skipped as if every client were
    // blocked, rather than grabbing into the blocked qBittorrent.
    #[tokio::test]
    async fn a_tick_whose_permitted_clients_take_no_episode_release_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;

        let metrics = stored_tick(&storage, &bus).await;

        assert_eq!(
            (None, 0),
            (
                metrics,
                indexer
                    .received_requests()
                    .await
                    .expect("request recording")
                    .len(),
            ),
            "nothing a permitted client takes is left, so no indexer is searched",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_tick_with_every_client_egress_blocked_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;

        let metrics = stored_tick(&storage, &bus).await;

        assert_eq!(None, metrics, "nothing is left to route to");
        assert_eq!(
            0,
            indexer
                .received_requests()
                .await
                .expect("request recording")
                .len(),
            "a skipped tick searches no indexer",
        );
        assert_eq!(
            0,
            failed_rows(&storage, episodes[0]).await,
            "a skipped tick stamps no Failed row",
        );
        storage.close().await;
    }

    async fn production_shaped_tick(
        episodes: &[u16],
        release: &str,
        indexer: MockServer,
    ) -> Vec<i64> {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, episodes).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", release, "/dl").await;
        assert_eq!(
            1,
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
            "qBittorrent is client 1",
        );
        assert_eq!(
            2,
            seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
            "Soulseek is client 2",
        );

        stored_tick(&storage, &bus).await.expect("the tick runs");

        assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the grab");
        let recorded = recorded_clients(&storage).await;
        storage.close().await;
        recorded
    }

    // Production runs qBittorrent id 1 beside Soulseek id 2, and every TV
    // release is a magnet or a `.torrent`: routing must keep each grab on id 1.
    #[tokio::test]
    async fn a_qbittorrent_only_install_grabs_tv_exactly_as_before() {
        assert_eq!(
            vec![1],
            production_shaped_tick(
                &[7],
                RELEASE_TITLE,
                tv_newznab_mock(RELEASE_TITLE, ROUTED_MAGNET).await,
            )
            .await,
            "an episode grab records qBittorrent, client 1",
        );
        assert_eq!(
            vec![1],
            production_shaped_tick(
                &[1, 2, 3],
                SEASON_PACK_TITLE,
                ranked_season_pack_query_indexer(
                    SERIES_TITLE,
                    3,
                    &[(SEASON_PACK_TITLE, ROUTED_MAGNET)],
                )
                .await,
            )
            .await,
            "a season-pack grab records qBittorrent, client 1",
        );
    }

    // Acceptance (air-date gate): an episode whose air date is still in the future
    // is not auto-searched — it is not even a candidate, so nothing is grabbed.
    #[tokio::test]
    async fn unaired_episode_is_not_auto_searched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        // Push the episode's air date past the tick.
        storage
            .episodes()
            .update(
                episodes[0],
                &cider_storage::EpisodeUpdate {
                    title: None,
                    aired_at: Some(at(20_000)),
                    monitored: None,
                },
            )
            .await
            .expect("update aired_at");
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0, metrics.considered,
            "an unaired episode is not a search candidate",
        );
        assert_eq!(0, metrics.grabbed, "nothing grabbed");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
    }

    // An episode missing for 30 days or more is searched once a day: the loop
    // stamps the episode it searched, and five hours on leaves it while its
    // series is due again.
    #[tokio::test]
    async fn an_episode_missing_for_over_thirty_days_is_searched_once_a_day() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1]).await;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let day = 86_400;
        let tick = |secs: i64| {
            rss_sync_once(
                &storage,
                &cache,
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
                SignedDuration::from_hours(4),
                move || at(secs),
            )
        };

        let first = tick(40 * day).await;
        let second = tick(40 * day + 5 * 3_600).await;

        assert_eq!(
            ((1, 0), Some(at(40 * day))),
            (
                (first.considered, second.considered),
                storage
                    .episodes()
                    .last_search_at(episodes[0])
                    .await
                    .expect("the episode's stamp"),
            ),
            "the episode is searched and stamped on day 40, then not again five hours on",
        );
    }

    #[tokio::test]
    async fn a_season_pack_search_stamps_every_episode_it_covers() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let ids = seed_series(&storage, 81189, &[1, 2]).await;
        let cache = dialling_cache();
        let strategy = TvAcquisition {
            storage: &storage,
            adapter_cache: &cache,
            events: &bus,
            router: Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            indexers: Vec::new(),
            season_searches: Mutex::new(HashMap::new()),
            left_to_other_runs: Arc::default(),
            lengths: HeldLengths::new(None),
        };
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let covered = storage.episodes().by_series(1).await.expect("episodes");
        let pack = TvSub::Pack {
            series: Arc::new(series),
            season: 3,
            covered,
            profile: hd_profile(),
            searched: Vec::new(),
        };

        strategy
            .mark_sub_searched(&pack, at(10_000))
            .await
            .expect("the pack's episodes are stamped");

        let stamps = storage
            .episodes()
            .last_searched(1)
            .await
            .expect("the episodes' stamps");
        assert_eq!(
            vec![Some(at(10_000)); 2],
            ids.iter()
                .map(|id| stamps.get(id).copied())
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn an_undated_episode_of_a_season_with_no_aired_episode_is_not_auto_searched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1]).await;
        storage
            .episodes()
            .update(
                episodes[0],
                &EpisodeUpdate {
                    title: None,
                    aired_at: Some(at(20_000)),
                    monitored: None,
                },
            )
            .await
            .expect("push the first episode's air date past the tick");
        let first = storage
            .episodes()
            .by_id(episodes[0])
            .await
            .expect("read the first episode")
            .expect("the first episode exists");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: first.series_id,
                season_id: first.season_id,
                number: 7,
                absolute_number: Some(7),
                title: Some("Episode 7".to_owned()),
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("an undated episode in the same season");
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (0, 0, 0),
            (metrics.considered, metrics.grabbed, client.enqueued_count()),
            "an undated episode of a season with no aired episode is not a search candidate",
        );
    }

    // A partly missing season whose per-episode searches came back empty two
    // cycles running is searched as a season pack on the next cycle.
    #[tokio::test]
    async fn a_partly_missing_season_falls_back_to_a_pack_after_two_empty_cycles() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv-81189/Breaking Bad/Season 03/S03E01.mkv".to_owned(),
                900_000_000,
                Some(QualityTier::WebDl1080p),
                None,
                at(5_000),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episodes[0]])
            .await
            .expect("attach");
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let mut grabbed = Vec::new();
        for cycle in 1..=3 {
            let metrics = rss_sync_once(
                &storage,
                &dialling_cache(),
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
                no_throttle(),
                move || at(10_000 * cycle),
            )
            .await;
            grabbed.push(metrics.grabbed);
        }

        assert_eq!(
            (vec![0, 0, 1], 1),
            (grabbed, client.enqueued_count()),
            "two empty cycles of per-episode searches, then the season pack is grabbed",
        );
    }

    #[tokio::test]
    async fn a_pack_grab_downloads_only_the_missing_episodes_files() {
        use wiremock::matchers::{method, path};
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv-81189/Breaking Bad/Season 03/S03E01.mkv".to_owned(),
                900_000_000,
                Some(QualityTier::WebDl1080p),
                None,
                at(5_000),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episodes[0]])
            .await
            .expect("attach");
        let season_id = storage
            .episodes()
            .by_id(episodes[0])
            .await
            .expect("episode read")
            .expect("episode")
            .season_id;
        for _ in 0..2 {
            storage
                .seasons()
                .note_search_cycle(&[season_id], SearchCycle::Empty)
                .await
                .expect("count an empty cycle");
        }
        let indexer = MockServer::start().await;
        let pack_query = super::season_pack_query(SERIES_TITLE, 3, super::TvQueryForm::Loop);
        let torrent_url = format!("{}/dl/pack.torrent", indexer.uri());
        mount_search(
            &indexer,
            Some(pack_query.text.as_str()),
            &feed(&[torznab_item(SEASON_PACK_TITLE, &torrent_url, 5040)]),
            Some(1),
        )
        .await;
        mount_search(&indexer, None, EMPTY_FEED, None).await;
        let episode_file = |number: u16| format!("Breaking.Bad.S03E0{number}.1080p.WEB-DL.mkv");
        let files: Vec<String> = (1..=3).map(episode_file).collect();
        let names: Vec<&str> = files.iter().map(String::as_str).collect();
        Mock::given(method("GET"))
            .and(path("/dl/pack.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(crate::tv::test::pack_torrent(SEASON_PACK_TITLE, &names)),
            )
            .mount(&indexer)
            .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (
                1,
                WantedFiles::new(vec![episode_file(2), episode_file(3)]).map(FileSelection::Only),
            ),
            (metrics.grabbed, client.last_enqueued_files()),
            "the pack downloads the files of the two episodes it covers, never the held episode's",
        );
    }

    struct SpanSeries {
        season_three: Vec<i64>,
        season_two: i64,
    }

    async fn seed_span_series(storage: &Storage, cycles: u32) -> SpanSeries {
        let season_three = seed_series(storage, 81189, &[1, 2, 3]).await;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: 1,
                number: 2,
                monitored: true,
            })
            .await
            .expect("season 2");
        let season_two = storage
            .episodes()
            .create(&NewEpisode {
                series_id: 1,
                season_id: season.id,
                number: 1,
                absolute_number: None,
                title: Some("Season Two Opener".to_owned()),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("season 2 episode")
            .id;
        let season_three_id = storage
            .episodes()
            .by_id(season_three[0])
            .await
            .expect("episode read")
            .expect("episode")
            .season_id;
        for _ in 0..cycles {
            storage
                .seasons()
                .note_search_cycle(&[season_three_id], SearchCycle::Empty)
                .await
                .expect("count an empty cycle");
        }
        SpanSeries {
            season_three,
            season_two,
        }
    }

    async fn span_query_indexer(releases: &[(&str, &str)]) -> MockServer {
        let span_query = crate::tv::acquisition::bare_query(SERIES_TITLE);
        let server = MockServer::start().await;
        let items: Vec<FeedItem<'_>> = releases
            .iter()
            .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
            .collect();
        mount_search(
            &server,
            Some(span_query.text.as_str()),
            &feed(&items),
            Some(1),
        )
        .await;
        mount_search(&server, None, EMPTY_FEED, None).await;
        server
    }

    async fn span_tick(storage: &Storage, client: &FakeDownloadClient) -> TickMetrics {
        let (bus, _disp) = quiet_bus();
        rss_sync_once(
            storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await
    }

    #[tokio::test]
    async fn a_season_whose_pack_search_stayed_empty_searches_the_series_spans() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_span_series(&storage, 3).await;
        let indexer = span_query_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let kinds = |subs: &[TvSub]| -> Vec<&'static str> {
            subs.iter()
                .map(|sub| match sub {
                    TvSub::Pack { .. } => "pack",
                    TvSub::Span { .. } => "span",
                    TvSub::Episode { .. } => "episode",
                    TvSub::Upgrade { .. } => "better copy",
                })
                .collect()
        };

        let at_three = strategy
            .plan(&missing_visit(&series), at(10_000))
            .await
            .expect("plans");
        let season_id = storage
            .episodes()
            .by_series(1)
            .await
            .expect("episodes")
            .into_iter()
            .find(|episode| episode.number == 3)
            .expect("an episode of season 3")
            .season_id;
        storage
            .seasons()
            .note_search_cycle(&[season_id], SearchCycle::Empty)
            .await
            .expect("a fourth empty cycle");
        let at_four = strategy
            .plan(&missing_visit(&series), at(10_000))
            .await
            .expect("plans");

        assert_eq!(
            vec!["pack", "episode", "episode", "episode", "episode"],
            kinds(&at_three),
            "three empty passes plan no span search",
        );
        assert_eq!(
            vec!["pack", "span", "episode", "episode", "episode", "episode"],
            kinds(&at_four),
            "the fourth empty pass plans the span search after the pack and before the episodes",
        );
        let span = &at_four[1];
        let TvSub::Span {
            seasons, covered, ..
        } = span
        else {
            panic!("the second sub-scope is the span search");
        };
        assert_eq!(
            (vec![3], 3),
            (seasons.clone(), covered.len()),
            "the span search is for season 3, the season whose pack stayed empty, and its missing episodes",
        );
        assert_eq!(
            SERIES_TITLE,
            span.query().text,
            "the span search asks for the bare series title",
        );
    }

    #[tokio::test]
    async fn a_span_release_covering_the_season_is_grabbed_and_covers_every_wanted_episode() {
        const SPAN_TITLE: &str = "Breaking.Bad.S01-S03.1080p.BluRay.x264-GROUP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let seeded = seed_span_series(&storage, 4).await;
        let indexer = span_query_indexer(&[(SPAN_TITLE, RELEASE_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = span_tick(&storage, &client).await;

        assert_eq!(
            (1, 1, Some(SPAN_TITLE.to_owned())),
            (
                metrics.grabbed,
                client.enqueued_count(),
                client.last_enqueued_title()
            ),
            "the span release is grabbed once",
        );
        for episode_id in seeded
            .season_three
            .iter()
            .chain(std::iter::once(&seeded.season_two))
        {
            assert_eq!(
                1,
                grabbed_rows(&storage, *episode_id).await,
                "every wanted episode of the seasons the span holds is covered by the one grab",
            );
        }
        assert!(
            storage
                .seasons()
                .empty_search_cycles(1)
                .await
                .expect("cycles")
                .values()
                .all(|&cycles| cycles == 0),
            "the grab's coverage starts the empty-search count again",
        );
    }

    async fn seed_three_span_seasons(storage: &Storage, cycles: u32) -> HashMap<u16, Vec<i64>> {
        let mut seasons = HashMap::from([(3, seed_series(storage, 81189, &[1, 2, 3]).await)]);
        for number in [1, 2] {
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id: 1,
                    number,
                    monitored: true,
                })
                .await
                .expect("season");
            let mut ids = Vec::new();
            for episode in [1, 2] {
                ids.push(
                    storage
                        .episodes()
                        .create(&NewEpisode {
                            series_id: 1,
                            season_id: season.id,
                            number: episode,
                            absolute_number: None,
                            title: Some(format!("S{number}E{episode}")),
                            aired_at: Some(at(1_000)),
                            monitored: true,
                        })
                        .await
                        .expect("episode")
                        .id,
                );
            }
            seasons.insert(number, ids);
        }
        let season_ids: Vec<i64> = storage
            .seasons()
            .by_series(1)
            .await
            .expect("seasons")
            .into_iter()
            .map(|season| season.id)
            .collect();
        for _ in 0..cycles {
            storage
                .seasons()
                .note_search_cycle(&season_ids, SearchCycle::Empty)
                .await
                .expect("count an empty cycle");
        }
        seasons
    }

    async fn history_rows(storage: &Storage, episode_id: i64, kind: EpisodeHistoryKind) -> usize {
        storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == kind)
            .count()
    }

    #[tokio::test]
    async fn a_span_grab_covers_only_the_seasons_its_release_spans() {
        const TWO_SEASONS: &str = "Breaking.Bad.S01-S02.1080p.BluRay.x264-GROUP";
        let rows_by_season = async |storage: &Storage,
                                    seasons: &HashMap<u16, Vec<i64>>,
                                    kind: EpisodeHistoryKind| {
            let mut rows = BTreeMap::new();
            for (&number, ids) in seasons {
                let mut count = 0;
                for &id in ids {
                    count += history_rows(storage, id, kind).await;
                }
                rows.insert(number, count);
            }
            rows
        };

        let TestStorage { storage, dir: _dir } = storage().await;
        let seasons = seed_three_span_seasons(&storage, 4).await;
        let indexer = span_query_indexer(&[(TWO_SEASONS, RELEASE_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let metrics = span_tick(&storage, &client).await;
        assert_eq!(
            (1, BTreeMap::from([(1, 2), (2, 2), (3, 0)])),
            (
                metrics.grabbed,
                rows_by_season(&storage, &seasons, EpisodeHistoryKind::Grabbed).await
            ),
            "a release spanning S01-S02 covers the episodes of those two seasons, not season 3's",
        );

        let TestStorage {
            storage: failing,
            dir: _failing_dir,
        } = cider_storage::test_util::storage().await;
        let seasons = seed_three_span_seasons(&failing, 4).await;
        let indexer = span_query_indexer(&[]).await;
        seed_indexer(&failing, "primary", &indexer).await;
        let (bus, _disp) = quiet_bus();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &failing,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        )
        .await
        .expect("the indexer list loads");
        let series = failing
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let subs = strategy
            .plan(&missing_visit(&series), at(10_000))
            .await
            .expect("plans");
        let span = subs
            .iter()
            .find(|sub| matches!(sub, TvSub::Span { .. }))
            .expect("the three empty seasons plan a span search");
        strategy
            .record_grab_failure(
                span,
                &pack_candidate("rid-two-seasons", TWO_SEASONS, false),
                at(10_000),
            )
            .await
            .expect("the failure is recorded");
        assert_eq!(
            BTreeMap::from([(1, 2), (2, 2), (3, 0)]),
            rows_by_season(&failing, &seasons, EpisodeHistoryKind::Failed).await,
            "a failed grab of the S01-S02 release backs off only the episodes it would have covered",
        );
    }

    #[tokio::test]
    async fn a_span_naming_other_seasons_only_is_refused() {
        const OTHER_SEASONS: &str = "Breaking.Bad.S01-S02.1080p.BluRay.x264-GROUP";
        const ANOTHER_SHOW: &str = "Better.Call.Saul.S01-S06.1080p.BluRay.x264-GROUP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let seeded = seed_span_series(&storage, 4).await;
        let indexer = span_query_indexer(&[
            (OTHER_SEASONS, RELEASE_MAGNET),
            (ANOTHER_SHOW, OTHER_MAGNET),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = span_tick(&storage, &client).await;

        assert_eq!(
            (0, 0),
            (metrics.grabbed, client.enqueued_count()),
            "a span of seasons 1-2 holds no wanted season 3 episode, and another show's span is not the series",
        );
        assert_eq!(
            0,
            grabbed_rows(&storage, seeded.season_three[0]).await,
            "nothing covers season 3",
        );
        let series = bare_series(SERIES_TITLE);
        let span_of_three = TvMatch::Span {
            series: series.titled(),
            seasons: &[3],
        };
        let title = "Breaking.Bad.S01-S04.1080p";
        let parsed = cider_parser::parse(title);
        let spanning = Candidate {
            title,
            parsed: &parsed,
            imdb_id: None,
        };
        assert!(
            super::matches(&span_of_three, spanning),
            "a span holding season 3 qualifies though its first season is 1",
        );
        assert!(
            !super::matches(
                &TvMatch::SeasonPack {
                    series: series.titled(),
                    season: 3,
                },
                spanning,
            ),
            "the season 3 pack search still refuses it as season 1",
        );
        for (title, qualifies) in [
            ("Breaking.Bad.The.Complete.Series.1080p.BluRay", true),
            ("Breaking.Bad.S03.Complete.1080p.BluRay", false),
            ("Better.Call.Saul.The.Complete.Series.1080p", false),
        ] {
            let parsed = cider_parser::parse(title);
            assert_eq!(
                qualifies,
                super::matches(
                    &span_of_three,
                    Candidate {
                        title,
                        parsed: &parsed,
                        imdb_id: None,
                    },
                ),
                "{title}: a complete series of the series spans season 3; one season beside Complete and another show's complete series do not",
            );
        }
    }

    // Acceptance (automated season packs): a fully-missing, fully-aired season is
    // grabbed as ONE season pack (preferred over per-episode) and the single grab
    // is mapped onto every covered episode's Grabbed row — no episode is
    // double-grabbed across the pack + per-episode paths.
    #[tokio::test]
    async fn full_missing_season_prefers_a_pack_and_maps_grabbed_to_every_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        // Only the season-pack query finds the pack, so the grab is the
        // season-pack pass's.
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            1, metrics.grabbed,
            "the whole-season pack is grabbed once, not once per episode",
        );
        assert_eq!(
            1,
            client.enqueued_count(),
            "exactly one enqueue for the pack"
        );
        assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
        assert_eq!(
            Some(SEASON_PACK_TITLE.to_owned()),
            client.last_enqueued_title(),
            "the season-pack grab carries the pack's title to the client",
        );
        for episode_id in &episodes {
            assert_eq!(
                1,
                grabbed_rows(&storage, *episode_id).await,
                "every covered episode gets exactly one Grabbed row (no double-grab)",
            );
        }
    }

    #[tokio::test]
    async fn a_season_unmonitored_while_its_pack_search_runs_gets_nothing_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let PackTick { enqueued, .. } =
            tick_with_the_pack_search_held(&storage, async |episodes| {
                set_monitoring(
                    &storage,
                    &episodes.iter().map(|&id| (id, false)).collect::<Vec<_>>(),
                )
                .await;
            })
            .await;

        assert_eq!(
            0, enqueued,
            "the season stopped being wanted during its pack search, so neither its pack nor any of its episodes is grabbed",
        );
    }

    #[tokio::test]
    async fn a_season_grabbed_while_its_pack_search_runs_is_not_grabbed_again() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let PackTick { enqueued, .. } =
            tick_with_the_pack_search_held(&storage, async |episodes| {
                let grab = storage
                    .grab_history()
                    .insert(&NewGrab {
                        external_id: Some("hash-pack".to_owned()),
                        media_target: Some(GrabTarget {
                            kind: GrabTargetKind::Series,
                            id: 1,
                        }),
                        ..test_util::new_grab("rid-pack", SEASON_PACK_TITLE, at(9_000).as_second())
                    })
                    .await
                    .expect("the grab row is stored");
                super::record_series_grab_coverage(
                    &storage,
                    episodes,
                    grab.id,
                    SEASON_PACK_TITLE,
                    at(9_000),
                )
                .await
                .expect("the grab covers every episode of the season");
            })
            .await;

        assert_eq!(
            0, enqueued,
            "a grab made during the pack search covers the season, so nothing is grabbed again",
        );
    }

    #[tokio::test]
    async fn a_season_filed_while_its_pack_search_runs_is_left_to_its_missing_episodes() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let PackTick { episodes, enqueued } =
            tick_with_the_pack_search_held(&storage, async |episodes| {
                let file = storage
                    .episode_files()
                    .create(&cider_storage::test_util::episode_file(
                        "/data/tv-81189/Breaking Bad/Season 03/Breaking Bad - S03E01.mkv"
                            .to_owned(),
                        900_000_000,
                        Some(QualityTier::WebDl1080p),
                        None,
                        at(9_000),
                    ))
                    .await
                    .expect("the episode file is stored");
                storage
                    .episode_files()
                    .attach(file.id, &episodes[..1])
                    .await
                    .expect("the file attaches to E01");
            })
            .await;

        let mut rows = Vec::new();
        for &episode in &episodes {
            rows.push(grabbed_rows(&storage, episode).await);
        }
        assert_eq!(
            (2, vec![0, 1, 1]),
            (enqueued, rows),
            "E01 landed during the pack search, so the pack is left and E02 and E03 are grabbed alone",
        );
    }

    #[tokio::test]
    async fn the_episode_pass_searches_its_sxxeyy_text() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7, 8]).await;
        let indexer = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_FEED))
            .mount(&indexer)
            .await;
        seed_indexer(&storage, "primary", &indexer).await;

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let asked: Vec<(String, String)> = indexer
            .received_requests()
            .await
            .expect("request recording")
            .iter()
            .map(|request| {
                let param = |name: &str| {
                    request
                        .url
                        .query_pairs()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.into_owned())
                        .unwrap_or_default()
                };
                (param("t"), param("q"))
            })
            .collect();
        assert_eq!(
            vec![
                ("search".to_owned(), "Breaking Bad S03".to_owned()),
                ("search".to_owned(), "Breaking Bad S03E07".to_owned()),
                ("search".to_owned(), "Breaking Bad S03E08".to_owned()),
            ],
            asked,
            "the tick asks a plain search for the season pack's text, then each episode's `Title SxxEyy` text",
        );
        storage.close().await;
    }

    // Acceptance (Search missing): the on-demand per-series auto-grab
    // grabs EVERY monitored, file-less episode now — not the picker — and records
    // a Grabbed history row per episode, returning the run tally.
    #[tokio::test]
    async fn search_series_missing_now_grabs_every_missing_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let indexer = per_episode_tv_indexer(&[
            ("S03E07", RELEASE_TITLE, RELEASE_MAGNET),
            (
                "S03E08",
                "Breaking.Bad.S03E08.1080p.WEB-DL.x264-FLUX",
                OTHER_MAGNET,
            ),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(2, summary.grabbed, "both missing episodes grabbed");
        assert_eq!(0, summary.errored, "no errors");
        assert_eq!(2, client.enqueued_count(), "two enqueues");
        assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
        assert_eq!(1, grabbed_rows(&storage, episodes[1]).await);
    }

    #[tokio::test]
    async fn search_series_missing_now_counts_one_error_when_its_indexers_cannot_be_listed() {
        const LOGGED: &str = "search-missing could not list indexers";
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");
        cider_test_support::fault::drop_table(&storage, "indexers").await;
        let logged_before = capture.text().matches(LOGGED).count();

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(
            (
                cider_api::SearchMissingSummary {
                    errored: 1,
                    ..cider_api::SearchMissingSummary::default()
                },
                true,
            ),
            (
                summary,
                capture.text().matches(LOGGED).count() > logged_before
            ),
            "an unreadable indexer list is one error, logged",
        );
    }

    // Search-missing runs inline behind the router's request timeout, so a
    // series' sub-scopes share ONE budget: the season pack and each episode get
    // what the ones before them left, and those the budget never reaches are
    // left for the automatic loop and counted, not searched.
    #[tokio::test]
    async fn search_missing_over_a_series_ends_at_its_aggregate_budget() {
        use std::time::Duration;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};

        const BUDGET: Duration = Duration::from_secs(6);
        // Each search takes most of the budget, so at most the season pack and
        // one episode are searched.
        const SEARCH: Duration = Duration::from_secs(4);
        // Searching one sub-scope past the budget adds a whole SEARCH; this much
        // slack over the budget still catches the five serial searches (20s) on a
        // loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2, 3, 4]).await;
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"<?xml version="1.0"?><caps><server title="mock"/></caps>"#),
            )
            .with_priority(1)
            .mount(&indexer)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(EMPTY_FEED)
                    .set_delay(SEARCH),
            )
            .mount(&indexer)
            .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");

        let started = std::time::Instant::now();
        let metrics = crate::acquire::engine::run_search_missing(
            &strategy,
            &missing_visit(&series),
            || at(10_000),
            BUDGET,
        )
        .await
        .expect("search-missing runs");
        let elapsed = started.elapsed();

        assert!(
            elapsed < BUDGET + SLACK,
            "the run ends near its {BUDGET:?} budget, not after every sub-scope's {SEARCH:?} search: took {elapsed:?}",
        );
        assert!(
            3 <= metrics.unreached,
            "the sub-scopes after the second are never reached: {metrics:?}",
        );
        // How many sub-scopes the budget reaches depends on the runner's real
        // clock, so `considered` and `unreached` are read back from the run. The
        // first sub-scope's indexer answers inside the budget; every later one's
        // is cut at what is left, so no indexer it asked answered.
        assert_eq!(
            TickMetrics {
                considered: metrics.considered,
                grabbed: 0,
                rejected: 1,
                errored: metrics.considered.saturating_sub(1),
                unmatched: 0,
                unreached: 5 - metrics.considered,
            },
            metrics,
            "the first sub-scope is searched and rejected, one cut short is a search error, and \
             the rest are reported unreached",
        );
        assert_eq!(0, client.enqueued_count(), "nothing is grabbed");
    }

    // One hanging indexer must not cost a search-missing sub-scope the release a
    // healthy indexer already returned: each indexer is cut at what is left of
    // the budget, and the answering one's release is still grabbed.
    #[tokio::test]
    async fn search_missing_keeps_the_answering_indexers_release_when_another_hangs() {
        use std::time::Duration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        // Waiting out the hanging indexer adds most of its STALL; this much
        // slack over the budget still catches that on a loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let answering = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "answering", &answering).await;
        let hanging = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(EMPTY_FEED)
                    .set_delay(STALL),
            )
            .mount(&hanging)
            .await;
        seed_indexer(&storage, "hanging", &hanging).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");

        let started = std::time::Instant::now();
        let metrics = crate::acquire::engine::run_search_missing(
            &strategy,
            &missing_visit(&series),
            || at(10_000),
            BUDGET,
        )
        .await
        .expect("search-missing runs");
        let elapsed = started.elapsed();

        assert!(
            elapsed < BUDGET + SLACK,
            "the run ends near its {BUDGET:?} budget, not after the hanging indexer's {STALL:?}: took {elapsed:?}",
        );
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the answering indexer's release is grabbed",
        );
        assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
    }

    // The season-pack pass hands each indexer, in order, what the ones before
    // it left: an indexer that spends the whole budget ends the pass, and the
    // next indexer is never dialled.
    #[tokio::test]
    async fn the_season_pack_pass_stops_at_a_spent_budget() {
        use std::time::Duration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        const BUDGET: Duration = Duration::from_secs(1);
        const STALL: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2]).await;
        let spending = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(EMPTY_FEED)
                    .set_delay(STALL),
            )
            .mount(&spending)
            .await;
        seed_indexer(&storage, "spending", &spending).await;
        let next = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "next", &next).await;
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");
        let subs = strategy
            .plan(&missing_visit(&series), at(10_000))
            .await
            .expect("the series plans");
        let pack = subs.first().expect("the missing season is planned");
        assert!(
            matches!(pack, TvSub::Pack { .. }),
            "the fully-missing season is searched as a pack first",
        );

        let found = strategy
            .search(pack, Some(BUDGET), at(10_000))
            .await
            .expect("the pack search succeeds");

        assert!(
            matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
            "the spending indexer returns nothing inside the budget",
        );
        assert_eq!(
            Some(0),
            next.received_requests()
                .await
                .map(|requests| requests.len()),
            "the indexer after the spent budget is never dialled",
        );
    }

    // Acceptance (fail-visibly): an indexer-list failure during search-missing must
    // surface as errored>=1, never a clean considered=0 tally the UI would toast as
    // "nothing missing to grab" (mirrors the movie search-missing errored path).
    #[tokio::test]
    async fn search_series_missing_now_reports_an_indexer_list_failure_as_errored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");
        let client = FakeDownloadClient::new();
        // Close the pool so listing indexers fails inside the run — the failure
        // must not be masked as a clean zero tally.
        storage.close().await;

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert!(
            summary.errored >= 1,
            "an indexer-list failure must be surfaced as errored, not a clean zero tally",
        );
        assert_eq!(0, summary.grabbed, "nothing is grabbed on the failure path");
    }

    // Acceptance (fail-closed attribution): the blocklist read happens INSIDE the
    // search, so a blocklist read failure on the TV leg must error the sub-scope —
    // exactly like the movie and music legs — never be isolated as a per-indexer fault
    // into an empty candidate set the engine would count as a rejection. Dropping the
    // table (rather than closing the pool) fails that read alone: the indexer list
    // still reads, the fan-out still runs, and the mock still serves a grabbable
    // release, so an isolated failure would be indistinguishable from "found nothing".
    #[tokio::test]
    async fn search_series_missing_now_reports_a_blocklist_read_failure_as_errored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");
        let client = FakeDownloadClient::new();
        cider_test_support::drop_table(&storage, "download_blocklist").await;

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert!(
            summary.errored >= 1,
            "a blocklist read failure must be surfaced as errored, not isolated as an indexer fault",
        );
        assert_eq!(0, summary.grabbed, "nothing is grabbed on the failure path");
        assert_eq!(
            0, summary.rejected,
            "a persistence fault is an error, not an empty-candidate-set rejection",
        );
        assert_eq!(
            0,
            client.enqueued_count(),
            "no enqueue fired on the failure path",
        );
    }

    // Acceptance: the on-demand auto-grab grabs nothing when the series is already
    // satisfied (every episode has a file) — `missing` is empty, so considered=0.
    #[tokio::test]
    async fn search_series_missing_now_is_a_noop_when_nothing_is_missing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        // Attach a file so the only episode drops out of `missing`.
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv-81189/Breaking Bad/Season 03/S03E07.mkv".to_owned(),
                900_000_000,
                Some(QualityTier::WebDl1080p),
                None,
                at(5_000),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episodes[0]])
            .await
            .expect("attach");
        let client = FakeDownloadClient::new();
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(0, summary.grabbed, "a satisfied series grabs nothing");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
    }

    // Acceptance: a release seen on the indexer that parses to no quality
    // tier is dropped before becoming a grab candidate, but is reported as
    // `unmatched` (not silently discarded) so a parser gap is diagnosable.
    #[tokio::test]
    async fn tick_reports_an_unparseable_release_as_unmatched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        // No source / resolution / codec tokens in the title → no quality tier →
        // disqualified. The tick sees it but cannot make it a grab candidate.
        let indexer =
            tv_newznab_mock("Breaking Bad bootleg no quality tokens", RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.considered, "the missing episode is considered");
        assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
        assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
        assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
        assert_eq!(0, client.enqueued_count(), "nothing is enqueued");
    }

    // Acceptance: a SECOND tick over the same fixture does NOT double-grab — the
    // recorded Grabbed row makes the episode ineligible.
    #[tokio::test]
    async fn second_tick_does_not_double_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(1, first.grabbed, "first tick grabs once");

        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(20_000),
        )
        .await;
        assert_eq!(0, second.grabbed, "second tick grabs nothing");
        assert_eq!(
            0, second.considered,
            "the open-grab episode is no longer a wanted candidate on the second tick \
             (the open-grab gate is the wanted predicate — skipped, not considered)",
        );

        assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "still exactly one Grabbed history row",
        );
    }

    // Acceptance (per-child grab_id link): a season-pack grab writes ONE
    // grab_history row and back-links every covered episode's Grabbed row to it.
    // Asserted through the open-grab freeze gate: `open_grabbed_episode_ids`
    // joins each episode's Grabbed row through `grab_id` to the grab's status, so
    // every covered episode coming back proves the link was written (a NULL
    // `grab_id` would drop the episode from the JOIN).
    #[tokio::test]
    async fn season_pack_grab_links_grab_id_on_every_covered_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        // Only the season-pack query finds the pack, so the grab is the
        // season-pack pass's.
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SEASON_PACK_TITLE).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(1, metrics.grabbed, "the season is grabbed once as a pack");

        let open: BTreeSet<i64> = storage
            .episode_history()
            .open_grabbed_episode_ids(1)
            .await
            .expect("open grabbed")
            .into_iter()
            .collect();
        assert_eq!(
            episodes.iter().copied().collect::<BTreeSet<i64>>(),
            open,
            "every covered episode's Grabbed row links to the pack's open grab",
        );
    }

    // A season pack grabbed via the MANUAL / ranked-picker path
    // (which records only the grab_history row, not per-episode coverage) must
    // still fan out the per-episode Grabbed rows through the shared coverage seam,
    // or the freeze gate is blind to it and the next RSS tick re-grabs every
    // episode of the season.
    #[tokio::test]
    async fn manual_pack_grab_records_coverage_visible_to_the_freeze_gate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        // The grab_history row a manual pack grab (service.grab) records — no
        // per-episode coverage yet, exactly the pre-fix state.
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-pack".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: 1,
                }),
                ..test_util::new_grab("rid-pack", SEASON_PACK_TITLE, at(10_000).as_second())
            })
            .await
            .expect("grab");
        assert!(
            storage
                .episode_history()
                .open_grabbed_episode_ids(1)
                .await
                .expect("open grabbed")
                .is_empty(),
            "pre-fix: the grab exists but no episode coverage, so the freeze gate is blind",
        );

        // The seam the manual grab path now runs: derive coverage from the title,
        // then record it.
        let covered: Vec<i64> = super::release_coverage(&storage, 1, SEASON_PACK_TITLE)
            .await
            .expect("covered")
            .expect("the title names a season")
            .ids();
        assert_eq!(
            episodes.iter().copied().collect::<BTreeSet<i64>>(),
            covered.iter().copied().collect::<BTreeSet<i64>>(),
            "a whole-season pack title covers every episode of that season",
        );
        super::record_series_grab_coverage(
            &storage,
            &covered,
            grab.id,
            SEASON_PACK_TITLE,
            at(10_000),
        )
        .await
        .expect("record coverage");

        let open: BTreeSet<i64> = storage
            .episode_history()
            .open_grabbed_episode_ids(1)
            .await
            .expect("open grabbed")
            .into_iter()
            .collect();
        assert_eq!(
            episodes.iter().copied().collect::<BTreeSet<i64>>(),
            open,
            "the manual pack grab is now visible to the freeze gate",
        );
    }

    #[tokio::test]
    async fn a_grab_of_a_release_naming_no_tier_records_its_coverage_with_no_quality() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series(&storage, 81189, &[1, 2]).await;
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-untiered".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: 1,
                }),
                ..test_util::new_grab(
                    "rid-untiered",
                    "Breaking.Bad.S03E02.x264-GRP",
                    at(10_000).as_second(),
                )
            })
            .await
            .expect("grab");

        for (episode_id, title) in [
            (episodes[0], "Breaking.Bad.S03E01.1080p.WEB-DL.x264-GRP"),
            (episodes[1], "Breaking.Bad.S03E02.x264-GRP"),
        ] {
            super::record_series_grab_coverage(&storage, &[episode_id], grab.id, title, at(10_000))
                .await
                .expect("record coverage");
        }

        let mut recorded = Vec::new();
        for &episode_id in &episodes {
            recorded.extend(
                storage
                    .episode_history()
                    .by_episode(episode_id)
                    .await
                    .expect("history")
                    .into_iter()
                    .map(|row| row.quality),
            );
        }
        assert_eq!(
            vec![Some(QualityTier::WebDl1080p), None],
            recorded,
            "a release naming no tier is recorded with no quality",
        );
    }

    #[tokio::test]
    async fn a_grab_of_a_release_naming_no_tier_announces_quality_null() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_series(&storage, 81189, &[1]).await;
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("series read")
            .expect("series");
        let episodes = storage
            .episodes()
            .by_series(series.id)
            .await
            .expect("episodes");
        let hook = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&hook)
            .await;
        let subscriber = Subscriber::new(
            "ops",
            SafeWebhookUrl::from_url_trusted(
                Url::parse(&format!("{}/hook", hook.uri())).expect("subscriber url"),
            ),
            None,
            vec!["cider.media.*".to_owned()],
        );
        let (events, dispatcher) =
            EventBus::start(BusConfig::default(), vec![subscriber]).expect("event bus");

        super::announce_episode_grab(
            &events,
            &series,
            3,
            &episodes,
            "Breaking.Bad.S03E01.x264-GRP",
        );
        drop(events);
        dispatcher
            .await
            .expect("the dispatcher drains its deliveries");

        let qualities: Vec<Value> = hook
            .received_requests()
            .await
            .expect("requests recorded")
            .iter()
            .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
            .map(|event| event["data"]["quality"].clone())
            .collect();
        assert_eq!(
            vec![Value::Null],
            qualities,
            "the grab event of a release naming no tier carries quality: null",
        );
    }

    // The Pack arm of `TvAcquisition::failure_history` aggregates the
    // WORST streak across its covered episodes — the max count paired with the
    // latest failure time, even when they come from different episodes.
    #[tokio::test]
    async fn pack_failure_backoff_aggregates_worst_across_covered_episodes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2]).await;
        // Episode 1: three failures, latest at t=500. Episode 2: one at t=900.
        for (episode_id, secs) in [
            (episodes[0], 300),
            (episodes[0], 400),
            (episodes[0], 500),
            (episodes[1], 900),
        ] {
            storage
                .episode_history()
                .record(&super::NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Failed,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: None,
                    created_at: at(secs),
                })
                .await
                .expect("failed row");
        }
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition {
            storage: &storage,
            adapter_cache: &cache,
            events: &bus,
            router: Arc::new(ClientList::qbittorrent(1, client.clone())),
            indexers: Vec::new(),
            season_searches: Mutex::new(HashMap::new()),
            left_to_other_runs: Arc::default(),
            lengths: HeldLengths::new(None),
        };
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let covered = storage.episodes().by_series(1).await.expect("episodes");
        let sub = TvSub::Pack {
            series: std::sync::Arc::new(series),
            season: 3,
            covered,
            profile: hd_profile(),
            searched: Vec::new(),
        };
        let streak = strategy.failure_history(&sub).await.expect("backoff");
        assert_eq!(
            ConsecutiveFailures::since(3, at(900)),
            streak,
            "max count (episode 1) with the latest failure time (episode 2)",
        );
    }

    // A season pack's outcome lands on its season and an episode's on the
    // episode, so the episode's panel reads the newer of the two.
    #[tokio::test]
    async fn a_pack_outcome_is_recorded_on_the_season_and_an_episode_outcome_on_the_episode() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2]).await;
        let cache = dialling_cache();
        let strategy = TvAcquisition {
            storage: &storage,
            adapter_cache: &cache,
            events: &bus,
            router: Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            indexers: Vec::new(),
            season_searches: Mutex::new(HashMap::new()),
            left_to_other_runs: Arc::default(),
            lengths: HeldLengths::new(None),
        };
        let series = Arc::new(
            storage
                .series()
                .by_id(1)
                .await
                .expect("by_id")
                .expect("series"),
        );
        let covered = storage.episodes().by_series(1).await.expect("episodes");
        let season_id = covered.first().expect("a seeded episode").season_id;
        let episode = covered.get(1).expect("the second seeded episode").clone();
        let episode_id = episode.id;
        let pack = TvSub::Pack {
            series: Arc::clone(&series),
            season: 3,
            covered,
            profile: hd_profile(),
            searched: Vec::new(),
        };
        let single = TvSub::Episode {
            series,
            index: Arc::new(std::iter::empty::<(u16, &Episode)>().collect()),
            episode,
            season: 3,
            profile: hd_profile(),
            searched: SearchedItem {
                last_search_at: None,
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
        };
        let pack_outcome = TargetSearchOutcome::NoResults;
        let episode_outcome = TargetSearchOutcome::AllBlocklisted { candidates: 2 };

        strategy
            .record_search_outcome(&pack, &pack_outcome.clone().into(), at(10_000))
            .await
            .expect("the pack outcome is recorded");
        strategy
            .record_search_outcome(&single, &episode_outcome.clone().into(), at(10_001))
            .await
            .expect("the episode outcome is recorded");

        let events = storage.activity_events();
        let on_season = events
            .latest_search_outcome(&[ActivitySubject::Season(season_id)])
            .await
            .expect("the season outcome reads back")
            .expect("the season has an outcome");
        let on_episode = events
            .latest_search_outcome(&[ActivitySubject::Episode(episode_id)])
            .await
            .expect("the episode outcome reads back")
            .expect("the episode has an outcome");
        assert_eq!(
            (
                (ActivitySubject::Season(season_id), pack_outcome),
                (ActivitySubject::Episode(episode_id), episode_outcome),
            ),
            (
                (on_season.subject, on_season.outcome),
                (on_episode.subject, on_episode.outcome),
            ),
            "the pack's outcome is the season's and the episode's its own",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_whose_searches_missed_a_source_counts_its_cycle_after_two_such_passes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2]).await;
        let cache = dialling_cache();
        let strategy = TvAcquisition {
            storage: &storage,
            adapter_cache: &cache,
            events: &bus,
            router: Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            indexers: Vec::new(),
            season_searches: Mutex::new(HashMap::new()),
            left_to_other_runs: Arc::default(),
            lengths: HeldLengths::new(None),
        };
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let covered = storage.episodes().by_series(1).await.expect("episodes");
        let season_id = covered.first().expect("a seeded episode").season_id;
        let episode = covered.get(1).expect("the second seeded episode").clone();
        let pack = TvSub::Pack {
            series: Arc::new(series.clone()),
            season: 3,
            covered,
            profile: hd_profile(),
            searched: Vec::new(),
        };
        let single = TvSub::Episode {
            series: Arc::new(series.clone()),
            index: Arc::new(std::iter::empty::<(u16, &Episode)>().collect()),
            episode,
            season: 3,
            profile: hd_profile(),
            searched: SearchedItem {
                last_search_at: None,
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
        };
        let missed = || SourceNames::new(["The Pirate Bay"]);
        let empty = |missed: SourceNames| SearchEnd::new(TargetSearchOutcome::NoResults, missed);
        let unavailable =
            SearchEnd::from(TargetSearchOutcome::SourcesUnavailable { sources: missed() });
        let passes = [
            vec![
                (&pack, empty(missed())),
                (&single, empty(SourceNames::default())),
            ],
            vec![(&pack, unavailable)],
            vec![(&pack, empty(missed()))],
            vec![
                (&pack, empty(SourceNames::default())),
                (&single, SearchEnd::from(TargetSearchOutcome::SearchError)),
            ],
            vec![(&pack, empty(SourceNames::default()))],
        ];
        let mut counts = Vec::new();
        for pass in passes {
            for (sub, end) in pass {
                strategy
                    .record_search_outcome(sub, &end, at(10_000))
                    .await
                    .expect("the outcome is recorded");
            }
            strategy
                .mark_searched(&missing_visit(&series), SearchTurn::Scheduled, at(10_000))
                .await
                .expect("the series is stamped");
            counts.push(
                storage
                    .seasons()
                    .empty_search_cycles(1)
                    .await
                    .expect("the counts read")
                    .get(&season_id)
                    .copied()
                    .expect("the season's count"),
            );
        }

        assert_eq!(
            vec![0, 0, 1, 1, 2],
            counts,
            "a pass that missed a source counts once the two passes before it missed one too, a \
             pass no source could answer counts nothing, and a pass with an errored search \
             weighs nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn release_coverage_scopes_a_single_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Season 3 with episodes 1, 2, 3 (seed_series creates season number 3).
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let covered = super::release_coverage(&storage, 1, "Breaking.Bad.S03E02.1080p")
            .await
            .expect("covered")
            .expect("the title names a season");
        assert_eq!(
            (vec![3], vec![episodes[1]]),
            (
                covered.seasons.keys().copied().collect::<Vec<_>>(),
                covered.ids()
            ),
            "an SxxEyy title covers only the named episode",
        );
    }

    #[tokio::test]
    async fn a_manual_span_grab_covers_every_season_it_spans() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let seeded = seed_span_series(&storage, 0).await;

        let covered =
            super::release_coverage(&storage, 1, "Breaking.Bad.S02-S03.1080p.BluRay.x264-GROUP")
                .await
                .expect("covered")
                .expect("the title spans seasons");

        assert_eq!(
            (
                vec![2, 3],
                std::iter::once(seeded.season_two)
                    .chain(seeded.season_three)
                    .collect::<Vec<_>>()
            ),
            (
                covered.seasons.keys().copied().collect::<Vec<_>>(),
                covered.ids()
            ),
            "a picker grab of an S02-S03 release covers the episodes of seasons 2 and 3, not season 2's alone",
        );
    }

    #[tokio::test]
    async fn a_title_naming_no_season_covers_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_series(&storage, 81189, &[1, 2, 3]).await;

        let covered = super::release_coverage(&storage, 1, "Breaking.Bad.1080p")
            .await
            .expect("covered");

        assert!(covered.is_none(), "a title naming no season covers nothing");
    }

    // Acceptance (wanted predicate re-opens on failure): an episode frozen by an
    // open grab re-opens for search once that grab flips to `failed` while the
    // episode is still file-less — the freeze is the grab's *live* status, not a
    // permanent "was ever grabbed" mark.
    #[tokio::test]
    async fn episode_reopens_after_its_grab_flips_to_failed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(1, first.grabbed, "first tick grabs the missing episode");
        assert_eq!(
            vec![episodes[0]],
            storage
                .episode_history()
                .open_grabbed_episode_ids(1)
                .await
                .expect("open grabbed"),
            "the episode is frozen while its grab is open",
        );

        // The reconciler retires the grab as failed (its download errored out).
        let grab = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .into_iter()
            .next()
            .expect("one open grab");
        storage
            .grab_history()
            .mark_status(grab.id, GrabStatus::Failed, 1_000)
            .await
            .expect("flip grab to failed");
        assert!(
            storage
                .episode_history()
                .open_grabbed_episode_ids(1)
                .await
                .expect("open grabbed")
                .is_empty(),
            "the episode is no longer frozen once its grab failed",
        );

        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(20_000),
        )
        .await;
        assert_eq!(
            1, second.grabbed,
            "the still file-less episode re-opens and is grabbed again",
        );
        assert_eq!(2, client.enqueued_count(), "a second enqueue fired");
    }

    // Acceptance (X-MEN regression): a stale series grab still in `grabbed`
    // status keeps its episodes frozen across ticks even with no live queue item
    // backing it — a repeated tick must NOT re-grab. Only once the reconciler
    // flips that stale grab to `failed` do the episodes become re-searchable.
    // (The bug this guards: freezing on "was ever grabbed" would strand the
    // episodes forever; freezing on the grab's live status re-opens them once the
    // stale grab is retired.)
    #[tokio::test]
    async fn xmen_stale_open_grab_freezes_episodes_until_flipped_failed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(1, first.grabbed, "the episode is grabbed once");

        // Second tick: the grab is stale (open, but nothing is progressing it) —
        // the episode must stay frozen, not be re-grabbed.
        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(20_000),
        )
        .await;
        assert_eq!(
            0, second.grabbed,
            "a stale-but-open grab keeps the episode frozen — no double-grab",
        );
        assert_eq!(
            0, second.considered,
            "the frozen episode is not a wanted candidate (open-grab gate = wanted predicate)",
        );
        assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");

        // The reconciler retires the stale grab.
        let grab = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .into_iter()
            .next()
            .expect("one open grab");
        storage
            .grab_history()
            .mark_status(grab.id, GrabStatus::Failed, 1_000)
            .await
            .expect("flip grab to failed");

        // Third tick: the episodes are re-searchable now the stale grab is gone.
        let third = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(30_000),
        )
        .await;
        assert_eq!(
            1, third.grabbed,
            "once the stale grab is failed the episode is re-searchable",
        );
        assert_eq!(2, client.enqueued_count(), "a second enqueue fired");
        assert_eq!(
            1,
            episodes.len(),
            "regression fixture is the single stranded episode",
        );
    }

    // Acceptance (blocklist filter): a release whose `release_id` is blocklisted
    // is skipped during selection; when it is the only candidate the episode is
    // rejected, never grabbed. Driven by grabbing once to learn the derived
    // `release_id`, blocklisting it, retiring the grab so the file-less episode
    // re-opens, and asserting the next tick rejects the blocklisted release
    // instead of re-grabbing it.
    #[tokio::test]
    async fn blocklisted_release_is_skipped_and_the_episode_is_rejected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(
            1, first.grabbed,
            "first tick grabs, recording the release_id"
        );

        // Blocklist the exact release the indexer serves, then retire the grab so
        // the still file-less episode re-opens for search.
        let grab = storage
            .grab_history()
            .list()
            .await
            .expect("grabs")
            .into_iter()
            .next()
            .expect("one grab");
        storage
            .blocklist()
            .insert(&cider_storage::NewBlocklistEntry {
                release_id: grab.release_id.clone(),
                title: Some(grab.title.clone()),
                target: None,
                reason: "test".to_owned(),
                indexer: None,
                blocklisted_at: 10_000,
            })
            .await
            .expect("blocklist the release");
        storage
            .grab_history()
            .mark_status(grab.id, GrabStatus::Failed, 1_000)
            .await
            .expect("flip grab to failed");

        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(20_000),
        )
        .await;
        assert_eq!(
            0, second.grabbed,
            "the sole candidate is blocklisted, so nothing is grabbed",
        );
        assert_eq!(
            1, second.rejected,
            "an all-blocklisted candidate set rejects the episode",
        );
        assert_eq!(1, client.enqueued_count(), "no second enqueue fired");
    }

    fn pack_candidate(release_id: &str, title: &str, blocklisted: bool) -> ReleaseView {
        ReleaseView::from_parts(ReleaseViewParts {
            release_id: release_id.to_owned(),
            title: title.to_owned(),
            download_url: RELEASE_MAGNET.to_owned(),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 1,
            seeders: Some(1),
            leechers: None,
            quality: "web-dl-1080p".to_owned(),
            published_at: 0,
            categories: vec![5040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: ScoreView {
                total: 100,
                components: BTreeMap::new(),
            },
            source_signals: None,
            expected_audio_count: None,
            blocklisted,
        })
    }

    const fn season_three_pack() -> TvMatch<'static> {
        TvMatch::SeasonPack {
            series: TitledSeries {
                title: SERIES_TITLE,
                original_title: None,
                year: None,
                aliases: &[],
            },
            season: 3,
        }
    }

    #[test]
    fn the_season_pack_scan_skips_a_flagged_pack_for_the_next_one() {
        let candidates = vec![
            pack_candidate("blocked", SEASON_PACK_TITLE, true),
            pack_candidate("single", RELEASE_TITLE, false),
            pack_candidate("clean", SEASON_PACK_TITLE, false),
        ];
        let pack = crate::acquire::query::pick(&candidates, |release| {
            season_three_pack().accepts_release(release)
        })
        .expect("a non-blocklisted whole-season pack remains");
        assert_eq!(
            "clean", pack.release_id,
            "a flagged pack is skipped, and a single episode never satisfies the pack predicate",
        );
    }

    #[test]
    fn an_all_flagged_pack_set_leaves_the_season_open() {
        let candidates = vec![pack_candidate("blocked", SEASON_PACK_TITLE, true)];
        let pack = crate::acquire::query::pick(&candidates, |release| {
            season_three_pack().accepts_release(release)
        });
        assert!(
            pack.is_none(),
            "every whole-season candidate flagged yields no pack to grab",
        );
    }

    // The season-pack pass picks inside its indexer scan, so a season whose only
    // packs belong to other shows must still hand them to the engine: its pick
    // then reports the target as rejected-every-candidate instead of the search
    // reading as empty — the silence that hides a too-strict predicate.
    #[tokio::test]
    async fn the_season_pack_search_hands_another_shows_pack_to_the_engine() {
        const OTHER_SHOW_PACK: &str = "Breaking.Bad.Insider.S03.1080p.WEB-DL.x264-FLUX";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[1, 2]).await;
        let indexer = tv_newznab_mock(OTHER_SHOW_PACK, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        let covered = storage.episodes().by_series(1).await.expect("episodes");
        let sub = TvSub::Pack {
            series: Arc::new(series),
            season: 3,
            covered,
            profile: hd_profile(),
            searched: Vec::new(),
        };

        let found = strategy
            .search(&sub, None, at(10_000))
            .await
            .expect("pack search");
        let PlanOutcome::Releases(releases) = found.value else {
            panic!("a season-pack search is never availability-gated");
        };
        let parsed = cider_parser::parse(OTHER_SHOW_PACK);
        assert_eq!(
            (vec![OTHER_SHOW_PACK], false),
            (
                releases
                    .iter()
                    .map(|release| release.title.as_str())
                    .collect::<Vec<_>>(),
                strategy.matches(
                    &sub,
                    Candidate {
                        title: OTHER_SHOW_PACK,
                        parsed: &parsed,
                        imdb_id: None,
                    },
                ),
            ),
            "the other show's pack reaches the engine, whose match then rejects it",
        );
        storage.close().await;
    }

    // Acceptance (throttle): a second tick inside the recheck window does no
    // search and does not even examine the series — `last_search_at` gates the
    // re-search instead of being a cosmetic ordering key. With no result yet (the
    // indexer returns nothing), the first tick stamps the series; the second tick,
    // one second later and well inside the hour-long window, skips it entirely.
    #[tokio::test]
    async fn tick_within_recheck_window_skips_the_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let failing = failing_newznab_mock().await;
        seed_indexer(&storage, "empty", &failing).await;
        let client = FakeDownloadClient::new();
        let recheck = SignedDuration::from_hours(1);

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            recheck,
            || at(10_000),
        )
        .await;
        assert_eq!(
            1, first.considered,
            "first tick examines the missing episode"
        );

        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            recheck,
            || at(10_001),
        )
        .await;
        assert_eq!(
            TickMetrics::default(),
            second,
            "a tick inside the recheck window does not re-examine the series",
        );
    }

    // Acceptance (throttle): once the recheck window has elapsed, the series
    // is examined again — the throttle delays the re-search, it does not disable
    // it.
    #[tokio::test]
    async fn tick_after_recheck_window_re_examines_the_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let failing = failing_newznab_mock().await;
        seed_indexer(&storage, "empty", &failing).await;
        let client = FakeDownloadClient::new();
        let recheck = SignedDuration::from_hours(1);

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            recheck,
            || at(10_000),
        )
        .await;
        assert_eq!(
            1, first.considered,
            "first tick examines the missing episode"
        );

        // One hour and a second later — past the window.
        let later = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            recheck,
            || at(13_601),
        )
        .await;
        assert_eq!(
            1, later.considered,
            "a tick past the recheck window re-examines the series",
        );
    }

    async fn status_of_episode(storage: &Storage, id: i64) -> AcquisitionStatusView {
        let axum::Json(status) = cider_api::acquisition_routes::episode::episode_acquisition(
            axum::extract::State(storage.clone()),
            axum::extract::State(cider_api::EventHub::new()),
            axum::extract::Path(id),
        )
        .await
        .expect("the acquisition status answers");
        status
    }

    async fn next_search_of_episode(storage: &Storage, id: i64) -> Timestamp {
        status_of_episode(storage, id)
            .await
            .next_search_at
            .expect("a missing episode has a next search")
            .parse()
            .expect("the next search is a timestamp")
    }

    // The series' run stamps the series at its end, so a post that died while
    // the run went on leaves the series stamped after it.
    #[tokio::test]
    async fn an_episode_whose_usenet_post_died_mid_run_is_searched_again_at_the_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let series_id = storage
            .episodes()
            .by_id(episodes[0])
            .await
            .expect("episode lookup")
            .expect("the seeded episode")
            .series_id;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let started = Timestamp::now();
        let minutes = |count| started + SignedDuration::from_mins(count);
        storage
            .episodes()
            .mark_searched(&episodes, minutes(-1))
            .await
            .expect("stamp the search that grabbed the dead post");
        let tick = |count| {
            rss_sync_once(
                &storage,
                &cache,
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
                SignedDuration::from_hours(4),
                move || minutes(count),
            )
        };

        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                },
                &episodes[..1],
            )
            .await;
        storage
            .series()
            .mark_searched(series_id, minutes(1))
            .await
            .expect("the run stamps its series at its end");
        let due_now = next_search_of_episode(&storage, episodes[0]).await <= Timestamp::now();
        let next = tick(5).await;
        let after = tick(10).await;

        assert_eq!(
            (true, 1, 0, true, ConsecutiveFailures::none()),
            (
                due_now,
                next.considered,
                after.considered,
                storage
                    .blocklist()
                    .release_ids()
                    .await
                    .expect("the blocklist")
                    .contains(&dead_post::release_id(0)),
                storage
                    .episode_history()
                    .consecutive_failures(episodes[0])
                    .await
                    .expect("the failure streak"),
            ),
            "the dead post is blocklisted, backs nothing off, and the next tick searches its \
             episode alone, never the season's pack",
        );
    }

    // Two missing episodes of one old season, both last searched 23 hours ago
    // on the daily tier: the second is due in an hour.
    #[tokio::test]
    async fn the_search_after_a_dead_post_stamps_neither_the_sibling_episode_nor_the_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let series_id = episode_of(&storage, episodes[0]).await.series_id;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let client = FakeDownloadClient::new();
        let last = Timestamp::now() - SignedDuration::from_hours(23);
        storage
            .episodes()
            .mark_searched(&episodes, last)
            .await
            .expect("stamp the episodes");
        storage
            .series()
            .mark_searched(series_id, last)
            .await
            .expect("stamp the series");
        let before = next_search_of_episode(&storage, episodes[1]).await;

        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                },
                &episodes[..1],
            )
            .await;
        let after_the_post = next_search_of_episode(&storage, episodes[1]).await;
        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            SignedDuration::from_hours(4),
            Timestamp::now,
        )
        .await;

        assert_eq!(
            [before; 2],
            [
                after_the_post,
                next_search_of_episode(&storage, episodes[1]).await,
            ],
            "neither the dead post nor the search it is owed stamps the sibling or the series",
        );
    }

    #[tokio::test]
    async fn a_dead_season_pack_is_searched_again_out_of_turn_and_stamps_only_what_it_covered() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let pack = seed_series(&storage, 81189, &[7, 8]).await;
        let Episode {
            series_id,
            season_id: pack_season,
            ..
        } = episode_of(&storage, pack[0]).await;
        let other_season = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 4,
                monitored: true,
            })
            .await
            .expect("season");
        let other = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: other_season.id,
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("episode")
            .id;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let client = FakeDownloadClient::new();
        let started = Timestamp::now();
        let last = at(started.as_second() - 3_600);
        let visited = at(started.as_second() + 300);
        storage
            .episodes()
            .mark_searched(&[pack[0], pack[1], other], last)
            .await
            .expect("stamp the episodes");
        storage
            .series()
            .mark_searched(series_id, last)
            .await
            .expect("stamp the series");

        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                },
                &pack,
            )
            .await;
        let tick = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            SignedDuration::from_hours(4),
            move || visited,
        )
        .await;

        let series_stamp = storage
            .series()
            .by_id(series_id)
            .await
            .expect("series lookup")
            .expect("the series")
            .last_search_at;
        let cycles = storage
            .seasons()
            .empty_search_cycles(series_id)
            .await
            .expect("the season counts");
        assert_eq!(
            (
                3,
                HashMap::from([(pack[0], visited), (pack[1], visited), (other, last)]),
                Some(last),
                HashMap::from([(pack_season, 1), (other_season.id, 0)]),
            ),
            (
                tick.considered,
                storage
                    .episodes()
                    .last_searched(series_id)
                    .await
                    .expect("the episodes' stamps"),
                series_stamp,
                cycles,
            ),
            "the pack and its two episodes are searched and stamped, the series is not, and \
             the empty search counts for the pack's season alone",
        );
    }

    async fn episode_of(storage: &Storage, episode_id: i64) -> Episode {
        storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("episode lookup")
            .expect("the seeded episode")
    }

    #[tokio::test]
    async fn a_dead_post_past_the_bound_of_one_covered_episode_backs_every_covered_one_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let series_id = storage
            .episodes()
            .by_id(episodes[0])
            .await
            .expect("episode lookup")
            .expect("the seeded episode")
            .series_id;
        let target = GrabTarget {
            kind: GrabTargetKind::Series,
            id: series_id,
        };
        let posts = DeadPosts::serve(&storage).await;
        for job in 0..7 {
            posts.retire(&storage, job, target, &episodes[..1]).await;
        }
        let within = failed_rows(&storage, episodes[0]).await;

        posts.retire(&storage, 7, target, &episodes).await;

        assert_eq!(
            (0, 1, 1),
            (
                within,
                failed_rows(&storage, episodes[0]).await,
                failed_rows(&storage, episodes[1]).await,
            ),
            "seven dead posts of one episode write no failure, and a pack covering it then writes one per episode",
        );
    }

    // Acceptance: an episode that already has a file is NOT grabbed (not
    // "missing").
    #[tokio::test]
    async fn episode_with_a_file_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        // Attach a file at the profile's cutoff to the episode so it drops out
        // of `missing` and is sought for no better copy.
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv-81189/Breaking Bad/Season 03/Breaking Bad - S03E07.mkv".to_owned(),
                900_000_000,
                Some(QualityTier::BluRay1080p),
                None,
                at(5_000),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episodes[0]])
            .await
            .expect("attach");
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0, metrics.considered,
            "an episode with a file is not a missing candidate",
        );
        assert_eq!(0, metrics.grabbed, "nothing grabbed");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
    }

    fn four_k_profile() -> QualityProfile {
        test_util::quality_profile(
            "4K",
            MediaType::Tv,
            &[
                QualityTier::WebDl2160p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            QualityTier::WebDl2160p,
        )
    }

    async fn hold_file(storage: &Storage, episodes: &[i64], name: &str, tier: Option<QualityTier>) {
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                format!("/data/tv-81189/Breaking Bad/Season 03/{name}"),
                900_000_000,
                tier,
                None,
                at(5_000),
            ))
            .await
            .expect("the held file is stored");
        storage
            .episode_files()
            .attach(file.id, episodes)
            .await
            .expect("the held file backs its episodes");
    }

    // S03E07 of a series on a 4K-cutoff profile, holding a WEB-DL 1080p file.
    async fn held_episode_below_its_cutoff(storage: &Storage) -> Vec<i64> {
        let episodes = seed_series_in(storage, 81189, &[7], four_k_profile(), None).await;
        hold_file(
            storage,
            &episodes,
            "Breaking Bad - S03E07 - WEBDL-1080p.mkv",
            Some(QualityTier::WebDl1080p),
        )
        .await;
        episodes
    }

    async fn tick_at(
        storage: &Storage,
        client: &FakeDownloadClient,
        recheck: SignedDuration,
        second: i64,
    ) -> TickMetrics {
        let (bus, _disp) = quiet_bus();
        rss_sync_once(
            storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            recheck,
            move || at(second),
        )
        .await
    }

    async fn latest_outcome(storage: &Storage, episode_id: i64) -> Option<TargetSearchOutcome> {
        storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Episode(episode_id)])
            .await
            .expect("the episode's search outcome")
            .map(|stored| stored.outcome)
    }

    #[tokio::test]
    async fn a_held_episode_below_its_cutoff_grabs_a_better_copy_covering_only_itself() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        hold_file(
            &storage,
            &episodes[..1],
            "Breaking Bad - S03E07 - WEBDL-1080p.mkv",
            Some(QualityTier::WebDl1080p),
        )
        .await;
        hold_file(
            &storage,
            &episodes[1..],
            "Breaking Bad - S03E08 - WEBDL-2160p.mkv",
            Some(QualityTier::WebDl2160p),
        )
        .await;
        let indexer =
            ranked_tv_indexer(&[(RELEASE_TITLE, RELEASE_MAGNET), (UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (1, 1, Some(UHD_MAGNET.to_owned()), [1, 0]),
            (
                metrics.considered,
                metrics.grabbed,
                client.last_enqueued_url(),
                [
                    grabbed_rows(&storage, episodes[0]).await,
                    grabbed_rows(&storage, episodes[1]).await,
                ],
            ),
            "the episode below its 4K cutoff is searched, its 4K copy is grabbed over the 1080p \
             one, and the grab covers that episode alone; the episode at its cutoff is not sought",
        );
    }

    // `episode` holding a WEB-DL 1080p file that answers `length`, on the disk.
    async fn hold_on_disk(
        storage: &Storage,
        folder: &Path,
        (number, episode): (u16, i64),
        length: LengthAnswer,
        extension: &str,
    ) -> PathBuf {
        let name = format!("Breaking Bad - S03E{number:02} - WEBDL-1080p.{extension}");
        let path = folder.join(name);
        std::fs::write(&path, length.file_end()).expect("write the held file");
        let row = test_util::episode_file(
            path.display().to_string(),
            900_000_000,
            Some(QualityTier::WebDl1080p),
            None,
            at(5_000),
        );
        let file = storage.episode_files().create(&row).await.expect("the row");
        storage
            .episode_files()
            .attach(file.id, &[episode])
            .await
            .expect("the held file backs its episode");
        path
    }

    const WHOLE: LengthAnswer = LengthAnswer::Stated(Duration::from_mins(45));

    #[tokio::test]
    async fn no_better_copy_is_sought_of_an_episode_whose_file_gives_no_length() {
        for length in [
            LengthAnswer::Unstated,
            LengthAnswer::Panics,
            LengthAnswer::Fails,
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let folder = TempDir::new().expect("the library");
            let episodes = seed_series_in(&storage, 81189, &[7], four_k_profile(), None).await;
            let held = hold_on_disk(&storage, folder.path(), (7, episodes[0]), length, "mkv").await;
            let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
            seed_indexer(&storage, "primary", &indexer).await;
            let client = FakeDownloadClient::new();

            let first = tick_at(&storage, &client, no_throttle(), 10_000).await;
            let searches = searches_received(&indexer).await;
            std::fs::write(held, WHOLE.file_end()).expect("exchange the held file");
            let second = tick_at(&storage, &client, no_throttle(), 10_060).await;

            assert_eq!(
                ((0, 0), 0, (1, 1)),
                (
                    (first.considered, first.grabbed),
                    searches,
                    (second.considered, second.grabbed),
                ),
                "{length:?}: nothing is searched or stamped until the file states its length",
            );
        }
    }

    // The other episode is missing, and its release names the held one too.
    #[tokio::test]
    async fn an_episode_held_in_a_container_that_states_no_length_is_neither_asked_nor_searched() {
        const DOUBLE: &str = "Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX";
        for (extension, asked) in [("avi", false), ("mkv", true)] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let folder = TempDir::new().expect("the library");
            let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
            let fails = LengthAnswer::Fails;
            let e7 = (7, episodes[0]);
            let held = hold_on_disk(&storage, folder.path(), e7, fails, extension).await;
            let indexer = ranked_tv_indexer(&[(DOUBLE, UHD_MAGNET)]).await;
            seed_indexer(&storage, "primary", &indexer).await;
            let client = FakeDownloadClient::new();

            let tick = tick_at(&storage, &client, no_throttle(), 10_000).await;

            assert_eq!(
                (1, 0, asked),
                (
                    tick.considered,
                    client.enqueued_count(),
                    0 < times_asked(&held),
                ),
                "{extension}: only the missing episode is searched, and the one release lands \
                 on the held one too",
            );
        }
    }

    // One turn over the missing E07 and the held E08 and E09, whose files answer
    // `held`, each episode with a 4K release of its own: which were grabbed and
    // stamped, and how many warnings name the library.
    async fn turn_over_held(held: [LengthAnswer; 2]) -> ([bool; 3], [bool; 3], usize) {
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _dir } = storage().await;
        let folder = TempDir::new().expect("the library");
        let ids = seed_series_in(&storage, 81189, &[7, 8, 9], four_k_profile(), None).await;
        let mut files = Vec::new();
        for (episode, answer) in [(8, ids[1]), (9, ids[2])].into_iter().zip(held) {
            files.push(hold_on_disk(&storage, folder.path(), episode, answer, "mkv").await);
        }
        let releases: Vec<(String, String)> = [7, 8, 9]
            .map(|number| {
                (
                    format!("Breaking.Bad.S03E0{number}.2160p.WEB-DL.x265-FLUX"),
                    format!("magnet:?xt=urn:btih:4c03e0{number}deadbeefcafef00dba5eba11feedface0"),
                )
            })
            .to_vec();
        let offers: Vec<(&str, &str)> = releases
            .iter()
            .map(|(title, magnet)| (title.as_str(), magnet.as_str()))
            .collect();
        let indexer = ranked_tv_indexer(&offers).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let turn = tick_at(&storage, &client, no_throttle(), 10_000);

        if held.contains(&LengthAnswer::Hangs) {
            cider_test_support::past_a_hang(turn, &files, Duration::from_secs(31)).await;
        } else {
            turn.await;
        }

        let stamps = storage
            .episodes()
            .last_searched(1)
            .await
            .expect("the episodes' stamps");
        let mut grabbed = [false; 3];
        let mut stamped = [false; 3];
        for (index, id) in ids.iter().enumerate() {
            grabbed[index] = 0 < grabbed_rows(&storage, *id).await;
            stamped[index] = stamps.contains_key(id);
        }
        let library = folder.path().display().to_string();
        let warnings = capture
            .text()
            .lines()
            .filter(|line| line.contains("WARN") && line.contains(&library))
            .count();
        (grabbed, stamped, warnings)
    }

    #[tokio::test]
    async fn a_held_episode_cider_could_not_ask_at_once_is_put_off_alone() {
        let sought = [true, false, true];
        assert_eq!(
            (sought, sought, 1),
            turn_over_held([LengthAnswer::Fails, WHOLE]).await,
        );
    }

    #[tokio::test]
    async fn a_held_episode_that_never_answers_ends_the_asking_of_its_turn() {
        let sought = [true, false, false];
        assert_eq!(
            (sought, sought, 1),
            turn_over_held([LengthAnswer::Hangs, WHOLE]).await,
            "the other held episode is put off unasked, and the missing one is searched",
        );
    }

    #[tokio::test]
    async fn a_better_copy_is_sought_of_an_episode_whose_file_is_gone_from_the_disk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let folder = TempDir::new().expect("the library");
        let episodes = seed_series_in(&storage, 81189, &[7], four_k_profile(), None).await;
        let e7 = (7, episodes[0]);
        let held = hold_on_disk(&storage, folder.path(), e7, WHOLE, "mkv").await;
        std::fs::remove_file(held).expect("the held file goes");
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let tick = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!((1, 1), (tick.considered, client.enqueued_count()));
    }

    // How often the stand-in was asked for the length of a file it cannot read.
    fn times_asked(file: &Path) -> usize {
        std::fs::read_to_string(format!("{}.asked", file.display()))
            .map_or(0, |asked| asked.lines().count())
    }

    // One file for both episodes lands on both, so the import would refuse it
    // for the held one's file.
    #[tokio::test]
    async fn no_release_naming_a_held_episode_whose_file_gives_no_length_is_grabbed() {
        const DOUBLE: &str = "Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX";
        for holds_the_first in [true, false] {
            for (length, grabbed) in [
                (WHOLE, 1),
                (LengthAnswer::Unstated, 0),
                (LengthAnswer::Fails, 0),
            ] {
                let TestStorage { storage, dir: _dir } = storage().await;
                let folder = TempDir::new().expect("the library");
                let episodes =
                    seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
                if holds_the_first {
                    hold_on_disk(&storage, folder.path(), (7, episodes[0]), WHOLE, "mkv").await;
                }
                hold_on_disk(&storage, folder.path(), (8, episodes[1]), length, "mkv").await;
                let indexer = ranked_tv_indexer(&[(DOUBLE, UHD_MAGNET)]).await;
                seed_indexer(&storage, "primary", &indexer).await;
                let client = FakeDownloadClient::new();

                tick_at(&storage, &client, no_throttle(), 10_000).await;

                assert_eq!(
                    grabbed,
                    client.enqueued_count(),
                    "{length:?}, the first episode held: {holds_the_first}",
                );
                if grabbed == 0 {
                    assert_eq!(
                        Some(TargetSearchOutcome::AllRefused { candidates: 1 }),
                        latest_outcome(&storage, episodes[0]).await,
                        "{length:?}, the first episode held: {holds_the_first}",
                    );
                }
            }
        }
    }

    async fn searches_received(indexer: &MockServer) -> usize {
        indexer
            .received_requests()
            .await
            .expect("the mock records its requests")
            .len()
    }

    #[tokio::test]
    async fn a_held_episode_whose_releases_rank_no_higher_is_searched_again_after_a_day_not_four_hours()
     {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = held_episode_below_its_cutoff(&storage).await;
        let indexer = ranked_tv_indexer(&[(RELEASE_TITLE, RELEASE_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let mut considered = Vec::new();
        for second in [10_000, 10_000 + 5 * HOUR, 10_000 + DAY] {
            let tick = tick_at(&storage, &client, SignedDuration::from_hours(4), second).await;
            considered.push(tick.considered);
        }

        assert_eq!(
            (
                vec![1, 0, 1],
                0,
                Some(TargetSearchOutcome::AllRefused { candidates: 1 }),
            ),
            (
                considered,
                client.enqueued_count(),
                latest_outcome(&storage, episodes[0]).await,
            ),
            "a held episode is searched for a better copy at once, not five hours on, then a day \
             after its search, and a search finding nothing ranked above its file refuses all",
        );
    }

    #[tokio::test]
    async fn a_better_copy_search_counts_no_empty_cycle_for_its_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = held_episode_below_its_cutoff(&storage).await;
        let Episode {
            series_id,
            season_id,
            ..
        } = episode_of(&storage, episodes[0]).await;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let mut considered = 0;
        for second in [10_000, 10_000 + DAY] {
            considered += tick_at(&storage, &client, no_throttle(), second)
                .await
                .considered;
        }

        let cycles = storage
            .seasons()
            .empty_search_cycles(series_id)
            .await
            .expect("the season counts");
        assert_eq!(
            (2, 0, Some(TargetSearchOutcome::NoResults)),
            (
                considered,
                cycles.get(&season_id).copied().unwrap_or_default(),
                latest_outcome(&storage, episodes[0]).await,
            ),
            "two empty better-copy searches record the episode's outcome and count no empty \
             cycle for its season",
        );
    }

    #[tokio::test]
    async fn a_better_copy_only_visit_stamps_no_series_and_a_new_episode_is_searched_on_its_own_turn()
     {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = held_episode_below_its_cutoff(&storage).await;
        let Episode {
            series_id,
            season_id,
            ..
        } = episode_of(&storage, episodes[0]).await;
        let aired_later = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id,
                number: 8,
                absolute_number: Some(8),
                title: Some("Episode 8".to_owned()),
                aired_at: Some(at(20_000)),
                monitored: true,
            })
            .await
            .expect("episode")
            .id;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let recheck = SignedDuration::from_hours(4);

        tick_at(&storage, &client, recheck, 10_000).await;
        let series_stamp = storage
            .series()
            .by_id(series_id)
            .await
            .expect("series lookup")
            .expect("the series")
            .last_search_at;
        tick_at(&storage, &client, recheck, 20_100).await;

        assert_eq!(
            (
                None,
                HashMap::from([(episodes[0], at(10_000)), (aired_later, at(20_100))]),
            ),
            (
                series_stamp,
                storage
                    .episodes()
                    .last_searched(series_id)
                    .await
                    .expect("the episodes' stamps"),
            ),
            "the better-copy search stamps its episode and not the series, so the episode that \
             airs within the series' recheck window is searched at the next tick",
        );
    }

    #[tokio::test]
    async fn a_held_episode_of_a_tier_the_profile_does_not_rank_is_never_searched_for_a_better_copy()
     {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7], four_k_profile(), None).await;
        hold_file(&storage, &episodes, "Breaking Bad - S03E07.mkv", None).await;
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (0, 0),
            (metrics.considered, client.enqueued_count()),
            "a held file whose quality the profile does not rank is not searched for a better copy",
        );
    }

    // An episode a picker grab brought before it aired holds a file below its
    // cutoff; TV never searches an episode that has not aired.
    #[tokio::test]
    async fn a_held_episode_that_has_not_aired_is_not_searched_for_a_better_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = held_episode_below_its_cutoff(&storage).await;
        storage
            .episodes()
            .update(
                episodes[0],
                &EpisodeUpdate {
                    title: None,
                    aired_at: Some(at(50_000)),
                    monitored: None,
                },
            )
            .await
            .expect("the episode airs later");
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let before = tick_at(&storage, &client, no_throttle(), 10_000).await;
        let aired = tick_at(&storage, &client, no_throttle(), 50_100).await;

        assert_eq!(
            (0, 1),
            (before.considered, aired.considered),
            "the held episode is searched for a better copy only once it has aired",
        );
    }

    #[tokio::test]
    async fn a_dead_post_on_a_better_copy_grab_owes_no_search_at_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = held_episode_below_its_cutoff(&storage).await;
        let series_id = episode_of(&storage, episodes[0]).await.series_id;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let posts = DeadPosts::serve(&storage).await;
        let client = FakeDownloadClient::new();
        let started = Timestamp::now().as_second();
        storage
            .episodes()
            .mark_searched(&episodes, at(started - 60))
            .await
            .expect("stamp the search that grabbed the dead post");

        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                },
                &episodes,
            )
            .await;
        let recheck = SignedDuration::from_hours(4);
        let next = tick_at(&storage, &client, recheck, started + 5 * 60).await;
        let its_turn = tick_at(&storage, &client, recheck, started + DAY).await;

        assert_eq!(
            (0, 1),
            (next.considered, its_turn.considered),
            "a dead post on a better copy's grab is not searched again at once; the episode \
             waits for its daily turn",
        );
    }

    #[tokio::test]
    async fn missing_episodes_are_searched_before_better_copies() {
        let TestStorage { storage, dir: _dir } = storage().await;
        held_episode_below_its_cutoff(&storage).await;
        let placement = Placement::seed(&storage, "/data/tv-273181", four_k_profile()).await;
        let missing = storage
            .series()
            .create(&test_util::new_series(
                273_181,
                "Better Call Saul",
                placement,
            ))
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: missing.id,
                number: 3,
                monitored: true,
            })
            .await
            .expect("season");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: missing.id,
                season_id: season.id,
                number: 7,
                absolute_number: Some(7),
                title: Some("Expenses".to_owned()),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("episode");
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        tick_at(&storage, &client, no_throttle(), 10_000).await;

        let asked: Vec<String> = indexer
            .received_requests()
            .await
            .expect("the indexer records its requests")
            .iter()
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "q")
                    .map(|(_, text)| text.into_owned())
            })
            .collect();
        assert_eq!(
            vec!["Better Call Saul S03E07", "Breaking Bad S03E07"],
            asked,
            "the other series' missing episode is searched before the held episode's better \
             copy, though the held one's series comes first in the walk",
        );
    }

    #[tokio::test]
    async fn search_missing_never_searches_a_held_episode_for_a_better_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = held_episode_below_its_cutoff(&storage).await;
        let series_id = episode_of(&storage, episodes[0]).await.series_id;
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let series = storage
            .series()
            .by_id(series_id)
            .await
            .expect("series lookup")
            .expect("the series");

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(
            (0, 0),
            (summary.considered, client.enqueued_count()),
            "search-missing searches missing episodes only",
        );
    }

    #[tokio::test]
    async fn a_held_episode_whose_better_copy_downloads_is_not_searched_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        held_episode_below_its_cutoff(&storage).await;
        let indexer = ranked_tv_indexer(&[(UHD_EPISODE, UHD_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let first = tick_at(&storage, &client, no_throttle(), 10_000).await;
        let a_day_on = tick_at(&storage, &client, no_throttle(), 10_000 + DAY).await;

        assert_eq!(
            (1, 0, 1),
            (first.grabbed, a_day_on.considered, client.enqueued_count()),
            "an episode whose better copy is downloading is not sought again",
        );
    }

    #[tokio::test]
    async fn a_better_copy_naming_two_held_episodes_is_grabbed_once_for_both() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        hold_file(
            &storage,
            &episodes,
            "Breaking Bad - S03E07-E08 - WEBDL-1080p.mkv",
            Some(QualityTier::WebDl1080p),
        )
        .await;
        let indexer =
            ranked_tv_indexer(&[("Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)])
                .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (1, 1, 1, vec![1, 1]),
            (
                metrics.considered,
                metrics.grabbed,
                client.enqueued_count(),
                grabbed_rows_of(&storage, &episodes).await,
            ),
            "one double-episode better copy is grabbed once, covering both episodes it names",
        );
    }

    #[tokio::test]
    async fn a_missing_episodes_grab_covers_the_held_episode_its_release_improves() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[8, 9], four_k_profile(), None).await;
        hold_file(
            &storage,
            &episodes[..1],
            "Breaking Bad - S03E08 - WEBDL-1080p.mkv",
            Some(QualityTier::WebDl1080p),
        )
        .await;
        let indexer =
            ranked_tv_indexer(&[("Breaking.Bad.S03E08E09.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)])
                .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

        let held = status_of_episode(&storage, episodes[0]).await;
        assert_eq!(
            (
                1,
                1,
                vec![1, 1],
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::OpenGrab],
            ),
            (
                metrics.grabbed,
                client.enqueued_count(),
                grabbed_rows_of(&storage, &episodes).await,
                held.verdict,
                held.gates,
            ),
            "the missing E9's grab covers the held E8 its release improves, so the release is \
             pushed once and E8 waits on it",
        );
    }

    // E8's Blu-ray 1080p ranks above the WEB-DL 1080p release that improves
    // E7's 720p.
    #[tokio::test]
    async fn a_grab_leaves_out_the_named_episode_its_release_would_not_improve() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        for (episode, name, tier) in [
            (
                episodes[0],
                "Breaking Bad - S03E07 - WEBDL-720p.mkv",
                QualityTier::WebDl720p,
            ),
            (
                episodes[1],
                "Breaking Bad - S03E08 - Bluray-1080p.mkv",
                QualityTier::BluRay1080p,
            ),
        ] {
            hold_file(&storage, &[episode], name, Some(tier)).await;
        }
        let indexer = ranked_tv_indexer(&[(
            "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-FLUX",
            RELEASE_MAGNET,
        )])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (
                2,
                1,
                vec![1, 0],
                Some(TargetSearchOutcome::AllRefused { candidates: 1 }),
                AcquisitionVerdict::Upgrading,
            ),
            (
                metrics.considered,
                client.enqueued_count(),
                grabbed_rows_of(&storage, &episodes).await,
                latest_outcome(&storage, episodes[1]).await,
                status_of_episode(&storage, episodes[1]).await.verdict,
            ),
            "the release improves E7 alone, so its grab covers E7 and E8 is still sought",
        );
    }

    #[tokio::test]
    async fn a_named_episode_another_run_is_grabbing_is_left_to_that_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        let indexer =
            ranked_tv_indexer(&[("Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX", UHD_MAGNET)])
                .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let _other_run = storage
            .claim_grab("tv", &episodes[1..])
            .expect("another run holds E8");

        tick_at(&storage, &client, no_throttle(), 10_000).await;

        assert_eq!(
            (1, vec![1, 0]),
            (
                client.enqueued_count(),
                grabbed_rows_of(&storage, &episodes).await,
            ),
            "E7's grab leaves out E8, which another run is grabbing",
        );
    }

    fn uhd_release(release_id: &str, title: &str) -> ReleaseView {
        let mut release = pack_candidate(release_id, title, false);
        release.quality = "WebDl2160p".to_owned();
        release
    }

    async fn planned_subs(strategy: &TvAcquisition<'_>, seeking: Seeking) -> Vec<TvSub> {
        let series = strategy
            .storage
            .series()
            .by_id(1)
            .await
            .expect("by_id")
            .expect("series");
        strategy
            .plan(&SeriesVisit { series, seeking }, at(10_000))
            .await
            .expect("plans")
    }

    #[tokio::test]
    async fn a_named_episode_another_run_grabbed_since_the_plan_is_not_covered_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        for (episode, name) in [
            (episodes[0], "Breaking Bad - S03E07 - WEBDL-1080p.mkv"),
            (episodes[1], "Breaking Bad - S03E08 - WEBDL-1080p.mkv"),
        ] {
            hold_file(&storage, &[episode], name, Some(QualityTier::WebDl1080p)).await;
        }
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let (bus, _disp) = quiet_bus();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        )
        .await
        .expect("the strategy");
        let subs = planned_subs(&strategy, Seeking::BetterCopies).await;
        let other_run = storage
            .claim_grab("tv", &episodes[1..])
            .expect("another run claims E8");
        strategy
            .record_grab(
                &subs[1],
                &uhd_release("rid-single", "Breaking.Bad.S03E08.2160p.WEB-DL.x265-NTB"),
                at(10_000),
            )
            .await
            .expect("the other run grabs E8");
        drop(other_run);

        strategy
            .record_grab(
                &subs[0],
                &uhd_release(
                    "rid-double",
                    "Breaking.Bad.S03E07E08.2160p.WEB-DL.x265-FLUX",
                ),
                at(10_000),
            )
            .await
            .expect("E7's grab");

        assert_eq!(
            vec![1, 1],
            grabbed_rows_of(&storage, &episodes).await,
            "E8 stays covered by the other run's grab alone",
        );
    }

    #[tokio::test]
    async fn a_failed_span_grab_backs_off_no_episode_it_left_to_another_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_series_in(&storage, 81189, &[7, 8], four_k_profile(), None).await;
        let indexer = ranked_tv_indexer(&[]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let (bus, _disp) = quiet_bus();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
        )
        .await
        .expect("the strategy");
        let subs = planned_subs(&strategy, Seeking::Missing).await;
        let sub = subs
            .iter()
            .find(|sub| matches!(sub, TvSub::Episode { episode, .. } if episode.id == episodes[0]))
            .expect("E7's search");
        let mut span = uhd_release("rid-span", "Breaking.Bad.S03-S04.2160p.WEB-DL.x265-FLUX");
        span.download_url = format!("{}/gone.torrent", indexer.uri());
        let other_run = storage
            .claim_grab("tv", &episodes[1..])
            .expect("another run claims E8");

        let grabbed = strategy.record_grab(sub, &span, at(10_000)).await;
        drop(other_run);
        strategy
            .record_grab_failure(sub, &span, at(10_000))
            .await
            .expect("the failure is recorded");

        let mut failed = Vec::new();
        for &episode in &episodes {
            failed.push(history_rows(&storage, episode, EpisodeHistoryKind::Failed).await);
        }
        assert_eq!(
            (true, vec![1, 0]),
            (grabbed.is_err(), failed),
            "E8 was left to the other run, so this run's failed grab holds it back from nothing",
        );
    }

    #[tokio::test]
    async fn the_better_copy_search_never_grabs_a_release_the_episode_was_grabbed_with_before() {
        let TestStorage { storage, dir: _dir } = storage().await;
        held_episode_below_its_cutoff(&storage).await;
        let server = MockServer::start().await;
        let items = [
            torznab_item(UHD_EPISODE, UHD_MAGNET, 5040),
            FeedItem {
                seeders: Some(5),
                ..torznab_item(UHD_OTHER_EPISODE, UHD_OTHER_MAGNET, 5040)
            },
        ];
        mount_search(&server, None, &feed(&items), None).await;
        seed_indexer(&storage, "primary", &server).await;
        let client = FakeDownloadClient::new();

        let first = tick_at(&storage, &client, no_throttle(), 10_000).await;
        let grab = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .into_iter()
            .next()
            .expect("the better copy's grab");
        storage
            .grab_history()
            .mark_status(grab.id, GrabStatus::Failed, 20_000)
            .await
            .expect("the grab fails");
        let a_day_on = tick_at(&storage, &client, no_throttle(), 10_000 + DAY).await;

        assert_eq!(
            (1, 1, Some(UHD_OTHER_MAGNET.to_owned())),
            (first.grabbed, a_day_on.grabbed, client.last_enqueued_url()),
            "after the better copy's grab failed, the next search passes over that release and \
             takes the other 4K copy",
        );
    }

    // Acceptance: per-indexer behaviour — two enabled indexers both produce a
    // result, yet the episode is grabbed exactly once. Under the engine one
    // episode is one sub-scope whose `search` fans the two indexers out
    // concurrently and merges their (identical) release into one ranked list, so
    // the sub-scope is considered once and grabbed once — the no-double-grab
    // dedup is structural (one sub-scope, one grab), not a reservation race.
    // Which indexer issued the HTTP request is intentionally
    // nondeterministic, so this asserts the deterministic invariant — exactly one
    // grab — not which mock received a request.
    #[tokio::test]
    async fn two_indexers_do_not_both_grab_the_same_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer_a = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        let indexer_b = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "alpha", &indexer_a).await;
        seed_indexer(&storage, "beta", &indexer_b).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.grabbed, "the episode is grabbed exactly once");
        assert_eq!(
            1, metrics.considered,
            "one episode sub-scope is considered once (its search fans both indexers out)",
        );
        assert_eq!(
            0, metrics.rejected,
            "the merged single sub-scope grabs — no per-indexer reserved-reject remains",
        );
        assert_eq!(0, metrics.errored, "no errors across the two indexers");
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "one Grabbed history row across both indexers",
        );
    }

    async fn one_release_indexer(
        title: &str,
        link: &str,
        size: u64,
        published: Timestamp,
        seeders: Option<u32>,
    ) -> MockServer {
        let body = feed(&[FeedItem {
            length: size,
            kind: None,
            pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC))
                .expect("an rfc 2822 date"),
            seeders,
            ..torznab_item(title, link, 5040)
        }]);
        let server = MockServer::start().await;
        mount_search(&server, None, &body, None).await;
        server
    }

    fn torrent_and_usenet_clients(
        qbit: &FakeDownloadClient,
        sab: &FakeDownloadClient,
    ) -> Arc<ClientList> {
        use cider_download::DownloadClientKind;

        use crate::acquire::ListedClient;

        Arc::new(ClientList(vec![
            ListedClient {
                id: 1,
                kind: DownloadClientKind::Qbittorrent,
                client: Arc::new(qbit.clone()),
            },
            ListedClient {
                id: 2,
                kind: DownloadClientKind::Sabnzbd,
                client: Arc::new(sab.clone()),
            },
        ]))
    }

    // Two torrent indexers answering one episode with two releases of equal
    // score: one search merges both indexers' answers, so the tie goes by the
    // releases' titles, whichever indexer answered first.
    #[tokio::test]
    async fn an_episode_tie_across_indexers_goes_by_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let published = Timestamp::now();
        let alpha = one_release_indexer(
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-NTb",
            RELEASE_MAGNET,
            900_000_000,
            published,
            Some(150),
        )
        .await;
        let beta = one_release_indexer(
            RELEASE_TITLE,
            OTHER_MAGNET,
            900_000_000,
            published,
            Some(150),
        )
        .await;
        seed_indexer(&storage, "alpha", &alpha).await;
        seed_indexer(&storage, "beta", &beta).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            Some(OTHER_MAGNET.to_owned()),
            client.last_enqueued_url(),
            "on a tie `…x264-FLUX` (the second indexer's) sorts before `…x264-NTb`",
        );
    }

    // The same release from two indexers is one candidate naming both, grabbed
    // once; which of the two served its link is pinned by
    // `a_merged_episode_release_is_grabbed_under_the_indexer_serving_its_link`.
    #[tokio::test]
    async fn one_release_two_indexers_answer_is_one_candidate_of_both() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let published = Timestamp::now();
        let alpha = one_release_indexer(
            RELEASE_TITLE,
            RELEASE_MAGNET,
            900_000_000,
            published,
            Some(150),
        )
        .await;
        let beta = one_release_indexer(
            RELEASE_TITLE,
            RELEASE_MAGNET,
            900_000_000,
            published,
            Some(150),
        )
        .await;
        seed_indexer(&storage, "alpha", &alpha).await;
        seed_indexer(&storage, "beta", &beta).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let strategy = TvAcquisition::new(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        )
        .await
        .expect("the indexer list loads");
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");
        let subs = strategy
            .plan(&missing_visit(&series), at(10_000))
            .await
            .expect("plan");
        let episode = subs
            .iter()
            .find(|sub| matches!(sub, TvSub::Episode { .. }))
            .expect("an episode sub-scope");

        let found = strategy
            .search(episode, None, at(10_000))
            .await
            .expect("the search runs");
        let PlanOutcome::Releases(releases) = found.value else {
            panic!("the episode search returns releases");
        };
        assert_eq!(
            vec![vec!["alpha".to_owned(), "beta".to_owned()]],
            releases
                .iter()
                .map(|release| release.indexers.clone())
                .collect::<Vec<_>>(),
        );

        rss_sync_once(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        let grabs = storage.grab_history().list().await.expect("grab rows");
        let labels: Vec<Option<String>> = grabs.into_iter().map(|grab| grab.indexer).collect();
        assert_eq!(1, client.enqueued_count());
        assert!(
            matches!(labels.as_slice(), [Some(label)] if label == "alpha" || label == "beta"),
            "one grab, labelled with one of the two indexers: {labels:?}",
        );
    }

    // A stored session that no longer reads leaves its indexer out of the
    // episode search; the other indexer still grabs.
    #[tokio::test]
    async fn an_indexer_whose_session_cannot_be_read_is_left_out_of_the_episode_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let broken = tv_newznab_mock(RELEASE_TITLE, OTHER_MAGNET).await;
        seed_indexer(&storage, "broken", &broken).await;
        let broken_id = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .find(|record| record.name == "broken")
            .expect("the broken indexer is stored")
            .id;
        storage
            .tracker_sessions()
            .upsert(broken_id, b"not a session", None, 100)
            .await
            .expect("store an unreadable session");
        let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "healthy", &healthy).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (0, 1, Some(RELEASE_MAGNET.to_owned())),
            (metrics.errored, metrics.grabbed, client.last_enqueued_url()),
        );
        assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
    }

    // A torrent indexer and a Usenet indexer answering one episode at an equal
    // score: the Usenet copy is grabbed.
    #[tokio::test]
    async fn the_episode_merge_prefers_usenet_on_a_tie() {
        use wiremock::matchers::{method, path};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let torrents = one_release_indexer(
            RELEASE_TITLE,
            RELEASE_MAGNET,
            900_000_000,
            Timestamp::now(),
            Some(150),
        )
        .await;
        let usenet = MockServer::start().await;
        let nzb = format!("{}/getnzb/1.nzb", usenet.uri());
        Mock::given(method("GET"))
            .and(path("/getnzb/1.nzb"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                    .as_slice(),
                "application/x-nzb",
            ))
            .mount(&usenet)
            .await;
        let usenet_feed =
            one_release_indexer(RELEASE_TITLE, &nzb, 950_000_000, at(1_700_000_000), None).await;
        seed_indexer(&storage, "torrents", &torrents).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "usenet",
                TrackerKind::Newznab,
                &format!("{}/api", usenet_feed.uri()),
                &[5040],
            ))
            .await
            .expect("indexer");
        let qbit = FakeDownloadClient::new();
        let sab = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            torrent_and_usenet_clients(&qbit, &sab),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (0, Some(nzb)),
            (qbit.enqueued_count(), sab.last_enqueued_url()),
            "the Usenet copy is grabbed on a tie, the torrent copy is not",
        );
    }

    // Acceptance: an unbuildable indexer row (a stored URL that does not parse)
    // is skipped inside the search fan-out — it neither errors the per-series
    // search nor aborts the tick, and a second healthy indexer still grabs the
    // episode.
    #[tokio::test]
    async fn an_unbuildable_indexer_is_skipped_and_the_tick_still_grabs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::None,
                ..test_util::new_indexer("broken", TrackerKind::Torznab, "not a url", &[5040])
            })
            .await
            .expect("broken indexer");
        let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "healthy", &healthy).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0, metrics.errored,
            "the unbuildable indexer is skipped by the search layer, not errored",
        );
        assert_eq!(
            1, metrics.grabbed,
            "the healthy indexer still grabs despite the broken one",
        );
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "the episode has a Grabbed row from the healthy indexer",
        );
    }

    // An indexer row listing no category serves no TV category code: the
    // episode search, which carries the TV codes, never dials it, and the
    // indexer that lists one still grabs.
    #[tokio::test]
    async fn an_indexer_listing_no_category_is_not_dialled_for_an_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let uncategorised = tv_newznab_mock(RELEASE_TITLE, OTHER_MAGNET).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "uncategorised",
                TrackerKind::Torznab,
                &format!("{}/api", uncategorised.uri()),
                &[],
            ))
            .await
            .expect("indexer");
        let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "healthy", &healthy).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            (0, 1, Some(RELEASE_MAGNET.to_owned())),
            (
                uncategorised
                    .received_requests()
                    .await
                    .expect("recorded requests")
                    .len(),
                metrics.grabbed,
                client.last_enqueued_url(),
            ),
            "the uncategorised indexer is never asked; the categorised one grabs",
        );
        assert_eq!(1, grabbed_rows(&storage, episodes[0]).await);
    }

    // The sync names each indexer to the search explicitly, which bypasses the
    // default fan-out's sit-out skip; a tracker whose run holds (here a failed
    // run its probe began) must still sit the tick out rather than be dialled.
    #[tokio::test]
    async fn a_sitting_out_indexer_is_not_dialled_by_the_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let benched = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "benched", &benched).await;
        let benched_id = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .find(|record| record.name == "benched")
            .expect("the benched indexer is stored")
            .id;
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: benched_id,
                probed_at: 1,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: ProbeVerdict::Failed {
                    cause: SourceCause::Failed,
                    reason: "indexer refused the probe".to_owned(),
                },
            })
            .await
            .expect("store the failed probe");
        let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "healthy", &healthy).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0,
            benched
                .received_requests()
                .await
                .expect("request recording is on")
                .len(),
            "the sitting-out indexer is never dialled",
        );
        assert_eq!(1, metrics.grabbed, "the healthy indexer still grabs");
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "the episode has a Grabbed row from the healthy indexer",
        );
    }

    // A 429 answer mid-tick throttles the indexer for the rest of the tick: the
    // fully-missing season's pack sub-scope meets the rate limit, and the
    // per-episode sub-scopes that follow must not dial it again through the
    // per-indexer filter, which bypasses the search's own skip.
    #[tokio::test]
    async fn an_indexer_rate_limited_mid_tick_is_not_dialled_again_that_tick() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7, 8]).await;
        let limited = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&limited)
            .await;
        seed_indexer(&storage, "limited", &limited).await;
        let healthy = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "healthy", &healthy).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let searches = |requests: Vec<wiremock::Request>| -> BTreeSet<String> {
            requests
                .into_iter()
                .filter(|request| request.url.path() == "/api")
                .map(|request| request.url.to_string())
                .collect()
        };
        let healthy_searches = searches(healthy.received_requests().await.expect("recording"));
        let limited_searches = searches(limited.received_requests().await.expect("recording"));
        assert_eq!(
            3,
            healthy_searches.len(),
            "the tick ran the pack and both episode sub-scopes: {healthy_searches:?}",
        );
        assert_eq!(
            1,
            limited_searches.len(),
            "only the first sub-scope dials the rate-limited indexer: {limited_searches:?}",
        );
        let record = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .find(|record| record.name == "limited")
            .expect("the limited indexer is stored");
        assert_eq!(
            Some(SourceCause::RateLimited),
            record.sit_out.map(|run| run.cause()),
            "the rate limit sits the indexer out as a rate limit",
        );
    }

    // A TV source sitting out for a probe-cleared cause is treated like a disabled row: with it the
    // only TV source, the tick searches nothing, records no outcome and counts no empty cycle.
    #[tokio::test]
    async fn a_tick_whose_only_tv_source_sits_out_for_a_probe_cleared_cause_counts_no_empty_cycle()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let parked = MockServer::start().await;
        seed_indexer(&storage, "parked", &parked).await;
        let parked_id = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .find(|record| record.name == "parked")
            .expect("the parked indexer")
            .id;
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: parked_id,
                probed_at: 1,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: std::time::Duration::from_secs(1),
                verdict: ProbeVerdict::Failed {
                    cause: SourceCause::Failed,
                    reason: "indexer refused the probe".to_owned(),
                },
            })
            .await
            .expect("store the failed probe");

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let recorded = storage
            .activity_events()
            .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        let cycles: Vec<u32> = storage
            .seasons()
            .empty_search_cycles(1)
            .await
            .expect("cycles")
            .into_values()
            .collect();
        assert_eq!(
            (0, None, vec![0]),
            (metrics.considered, recorded, cycles),
            "a source parked for a probe-cleared cause changes nothing, as a disabled row does",
        );
    }

    #[tokio::test]
    async fn an_episode_whose_only_source_sits_out_rate_limited_records_no_source_available() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let unasked = MockServer::start().await;
        seed_indexer(&storage, "limited", &unasked).await;
        let limited = storage
            .indexers()
            .list()
            .await
            .expect("list indexers")
            .into_iter()
            .find(|record| record.name == "limited")
            .expect("the limited indexer")
            .id;
        storage
            .sit_outs()
            .note_search(
                Timestamp::now().as_second(),
                &[cider_storage::SearchDial {
                    outcome: cider_storage::IndexerSearchOutcome {
                        indexer_id: limited,
                        kind: cider_storage::SearchOutcomeKind::RateLimited,
                        cache: None,
                        duration: std::time::Duration::from_secs(1),
                    },
                    reason: "indexer rate limited".to_owned(),
                    retry_after: Some(std::time::Duration::from_hours(1)),
                }],
            )
            .await
            .expect("a rate limit");

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                (1, 0),
                Some(TargetSearchOutcome::SourcesUnavailable {
                    sources: SourceNames::new(["limited"]),
                }),
                0,
            ),
            (
                (metrics.rejected, metrics.errored),
                outcome,
                unasked.received_requests().await.expect("recording").len(),
            ),
            "the tick dials nothing and records that no source was available, naming the one \
             that sat out",
        );
    }

    // A 500-returning indexer, the only one, answers nothing: the tick completes
    // with nothing grabbed and no abort, and the episode's search is a search
    // error, not "no results".
    #[tokio::test]
    async fn an_episode_search_no_indexer_answered_is_a_search_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let failing = failing_newznab_mock().await;
        seed_indexer(&storage, "broken", &failing).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[cider_storage::ActivitySubject::Episode(episodes[0])])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(cider_storage::TargetSearchOutcome::SearchError),
                0,
            ),
            (metrics, outcome, client.enqueued_count()),
            "nothing is grabbed, and the search no indexer answered is errored as a search error",
        );
    }

    // A tick with no enabled indexers grabs nothing and records no error.
    #[tokio::test]
    async fn tick_with_no_indexers_is_a_noop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(TickMetrics::default(), metrics, "no indexers, nothing done");
        assert_eq!(0, client.enqueued_count());
    }

    // slskd answers only the album search, so it is no TV source.
    #[tokio::test]
    async fn tick_with_only_a_soulseek_indexer_is_a_noop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let _episodes = seed_series(&storage, 81189, &[7]).await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "slskd",
                TrackerKind::Soulseek,
                "http://127.0.0.1:1",
                &[],
            ))
            .await
            .expect("the soulseek indexer");
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            TickMetrics::default(),
            metrics,
            "a Soulseek row is no TV source: nothing is searched, stamped or recorded",
        );
        storage.close().await;
    }

    // Lets a test drive the auto-grab down the `.torrent`-fetch path instead of a magnet.
    async fn torrent_url_indexer(torrent_path: &str, torrent_bytes: &[u8]) -> MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = MockServer::start().await;
        let link = format!("{}{torrent_path}", server.uri());
        let body = feed(&[torznab_item(RELEASE_TITLE, &link, 5040)]);
        mount_search(&server, None, &body, None).await;
        Mock::given(method("GET"))
            .and(path(torrent_path.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent_bytes.to_vec()))
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    async fn slow_pack_torrent_indexer(fetch_delay: std::time::Duration) -> MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = MockServer::start().await;
        let link = format!("{}/dl/pack.torrent", server.uri());
        let body = feed(&[torznab_item(SEASON_PACK_TITLE, &link, 5040)]);
        mount_search(&server, None, &body, None).await;
        Mock::given(method("GET"))
            .and(path("/dl/pack.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(b"d8:announce4:test4:infod4:name4:packee".to_vec())
                    .set_delay(fetch_delay),
            )
            .mount(&server)
            .await;
        server
    }

    // Search-missing runs inline behind the router timeout, which drops the
    // request wherever it is. A season-pack grab it already started must still
    // end recorded — its grab row and every covered episode's `Grabbed` row — or
    // the freeze gate cannot see the live download and the season is grabbed
    // again.
    #[tokio::test]
    async fn a_pack_grab_the_request_timeout_cuts_off_still_records_its_coverage() {
        use std::time::Duration;

        const TORRENT_FETCH: Duration = Duration::from_secs(3);
        // Past the instant search, while the grab's `.torrent` fetch still waits.
        const REQUEST_CUT: Duration = Duration::from_secs(1);
        const RECORD_WAIT: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let indexer = slow_pack_torrent_indexer(TORRENT_FETCH).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");

        let request = super::search_series_missing_now(
            &storage,
            &cache,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        );
        let cut = tokio::time::timeout(REQUEST_CUT, request).await;
        assert!(
            cut.is_err(),
            "the request is dropped while its pack grab fetches the .torrent",
        );
        let covered = tokio::time::timeout(RECORD_WAIT, async {
            loop {
                let open = storage
                    .episode_history()
                    .open_grabbed_episode_ids(series.id)
                    .await
                    .expect("open grabbed");
                if open.len() == episodes.len() {
                    return open;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cut-off pack grab still records its coverage");

        assert_eq!(1, client.enqueued_count(), "the pack is enqueued once");
        assert_eq!(
            episodes.iter().copied().collect::<BTreeSet<i64>>(),
            covered.into_iter().collect::<BTreeSet<i64>>(),
            "every covered episode's Grabbed row links the pack's grab row, so the freeze gate sees the download",
        );
    }

    // Acceptance: when the chosen release is a `.torrent` URL
    // (not a magnet), the RSS auto-grab must fetch the file and enqueue it with
    // inline bytes — the synchronous qBittorrent file-part path — rather than
    // handing qBit the URL to fetch asynchronously.
    #[tokio::test]
    async fn tick_fetches_torrent_bytes_for_a_torrent_url_release() {
        const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name7:S03E07ee";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = torrent_url_indexer("/dl/S03E07.torrent", TORRENT_BYTES).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, metrics.grabbed, "exactly one grab fired");
        assert_eq!(0, metrics.errored, "no errors");
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(
            Some(bytes::Bytes::from_static(TORRENT_BYTES)),
            client.last_enqueued_content(),
            "the auto-grab must enqueue the fetched torrent bytes (file-part path), not a bare URL",
        );
        assert_eq!(
            1,
            grabbed_rows(&storage, episodes[0]).await,
            "one Grabbed history row for the episode",
        );
    }

    // A `.torrent` URL the egress policy refuses condemns that release, not the
    // operator's configuration: the grab stamps a `Failed` row so the backoff
    // damps the episode. Were it exempted like a refused stored URL, the
    // same refused release would be re-picked every tick.
    #[tokio::test]
    async fn a_refused_torrent_url_records_a_grab_failure_for_backoff() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7]).await;
        let indexer = MockServer::start().await;
        let body = feed(&[torznab_item(
            RELEASE_TITLE,
            "http://169.254.169.254/dl/S03E07.torrent",
            5040,
        )]);
        mount_search(&indexer, None, &body, None).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(0, metrics.grabbed, "the refused release is not grabbed");
        assert_eq!(1, metrics.errored, "the refused grab counts as an error");
        assert_eq!(0, client.enqueued_count(), "nothing reaches the client");
        let failed = storage
            .episode_history()
            .by_episode(episodes[0])
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Failed)
            .count();
        assert_eq!(
            1, failed,
            "the refused grab stamps one Failed row, so the backoff damps the episode",
        );
    }

    #[tokio::test]
    async fn a_series_copy_whose_grab_is_refused_twice_is_blocklisted() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let indexer = MockServer::start().await;
        let link = format!("{}/dl/S03E07.torrent", indexer.uri());
        let body = feed(&[torznab_item(RELEASE_TITLE, &link, 5040)]);
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&indexer)
            .await;
        Mock::given(method("GET"))
            .and(path("/dl/S03E07.torrent"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&indexer)
            .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let clients = Arc::new(ClientList::qbittorrent(1, client.clone()));
        let blocklisted = || async {
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .into_iter()
                .map(|entry| (entry.target_title, entry.reason))
                .collect::<Vec<_>>()
        };

        let first = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            clients.clone(),
            no_throttle(),
            || at(10_000),
        )
        .await;
        let after_first = blocklisted().await;
        // Five hours on: past the 4 h backoff a failed grab may start.
        let second = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            clients,
            no_throttle(),
            || at(28_000),
        )
        .await;

        assert_eq!(
            (
                (1, 1),
                Vec::new(),
                vec![(
                    Some(SERIES_TITLE.to_owned()),
                    "grab refused twice: torrent fetch returned status 404 Not Found".to_owned(),
                )],
                0,
            ),
            (
                (first.errored, second.errored),
                after_first,
                blocklisted().await,
                client.enqueued_count(),
            ),
            "refused once the copy is not blocklisted; refused twice it is, for its series",
        );
    }

    // One row of `tests/fixtures/tv_identity/corpus.json`: a library series, a release title an indexer advertised for it, and whether the release really is that series.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct IdentityCase {
        series: String,
        year: Option<u16>,
        #[serde(default)]
        original_title: Option<String>,
        release: String,
        accept: bool,
        source: String,
        #[serde(default)]
        shape: Option<String>,
    }

    impl IdentityCase {
        fn describe(&self) -> String {
            format!(
                "[{}{}] series {:?} ({:?}) <- release {:?}",
                self.source,
                self.shape
                    .as_deref()
                    .map(|shape| format!(": {shape}"))
                    .unwrap_or_default(),
                self.series,
                self.year,
                self.release,
            )
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct LoopTake {
        enqueued: usize,
        covered_every_episode: bool,
    }

    impl LoopTake {
        const NOTHING: Self = Self {
            enqueued: 0,
            covered_every_episode: false,
        };

        fn is_one_season_pack_grab(self) -> bool {
            self.enqueued == 1 && self.covered_every_episode
        }
    }

    fn identity_corpus() -> Vec<IdentityCase> {
        let path: PathBuf = [
            env!("CARGO_MANIFEST_DIR"),
            "tests",
            "fixtures",
            "tv_identity",
            "corpus.json",
        ]
        .iter()
        .collect();
        let body = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("identity corpus {} unreadable: {err}", path.display()));
        serde_json::from_str(&body).expect("the identity corpus deserialises")
    }

    fn is_pack_shaped(release: &str) -> bool {
        let parsed = cider_parser::parse(release);
        parsed.season.is_some() && parsed.episodes.is_empty()
    }

    // A TV profile allowing every video tier, so no identity case is dropped for its quality — only the acceptance decision is under test.
    fn any_video_profile() -> QualityProfile {
        let ladder = QualityTier::video_ladder();
        QualityProfile {
            name: "Any".to_owned(),
            media_type: MediaType::Tv,
            allowed: ladder.iter().copied().collect(),
            preferred_order: ladder.iter().rev().copied().collect(),
            upgrade_allowed: false,
            cutoff: QualityTier::BluRay2160p,
            language: ProfileLanguage::Any,
        }
    }

    // For a whole-season pack — a fully-missing two-episode season, so the season-pack pass is planned ahead of the per-episode pass.
    async fn seed_series_for_release(
        storage: &Storage,
        title: &str,
        year: Option<u16>,
        original_title: Option<&str>,
        release: &str,
    ) -> Vec<i64> {
        let parsed = cider_parser::parse(release);
        let season_number = parsed.season.unwrap_or(1);
        let numbers = if parsed.episodes.is_empty() {
            vec![1, 2]
        } else {
            parsed.episodes.clone()
        };
        let placement = Placement::seed(storage, "/data/tv", any_video_profile()).await;
        let series = storage
            .series()
            .create(&NewSeries {
                // Production rows carry the original title even when it equals
                // the display title.
                original_title: Some(original_title.unwrap_or(title).to_owned()),
                year,
                ..test_util::new_series(1, title, placement)
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: season_number,
                monitored: true,
            })
            .await
            .expect("season");
        let mut episode_ids = Vec::new();
        for number in numbers {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: Some(format!("Episode {number}")),
                    aired_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("episode");
            episode_ids.push(episode.id);
        }
        episode_ids
    }

    enum Offered {
        ToEveryQuery,
        ToThePackQuery,
    }

    async fn loop_take(
        title: &str,
        year: Option<u16>,
        original_title: Option<&str>,
        release: &str,
        offered: Offered,
    ) -> LoopTake {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes =
            seed_series_for_release(&storage, title, year, original_title, release).await;
        let indexer = match offered {
            Offered::ToEveryQuery => tv_newznab_mock(release, RELEASE_MAGNET).await,
            Offered::ToThePackQuery => {
                let season = cider_parser::parse(release)
                    .season
                    .expect("a release offered to the season-pack query names a season");
                season_pack_query_indexer(title, season, release).await
            }
        };
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let mut covered_every_episode = true;
        for episode in episodes {
            covered_every_episode &= 0 < grabbed_rows(&storage, episode).await;
        }
        LoopTake {
            enqueued: client.enqueued_count(),
            covered_every_episode,
        }
    }

    async fn futures_join_all<F, T>(futures: impl IntoIterator<Item = F>) -> Vec<T>
    where
        F: std::future::Future<Output = T>,
    {
        let mut pinned: Vec<std::pin::Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
        let mut results: Vec<Option<T>> = (0..pinned.len()).map(|_slot| None).collect();
        let mut remaining = pinned.len();
        std::future::poll_fn(|cx| {
            for (idx, future) in pinned.iter_mut().enumerate() {
                if results[idx].is_some() {
                    continue;
                }
                if let std::task::Poll::Ready(value) = future.as_mut().poll(cx) {
                    results[idx] = Some(value);
                    remaining -= 1;
                }
            }
            if remaining == 0 {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        results.into_iter().flatten().collect()
    }

    async fn loop_takes(
        cases: &[&IdentityCase],
        offered: fn(&IdentityCase) -> Offered,
    ) -> Vec<LoopTake> {
        let mut takes = Vec::with_capacity(cases.len());
        for batch in cases.chunks(IDENTITY_CASES_IN_FLIGHT) {
            takes.extend(
                futures_join_all(batch.iter().map(|case| {
                    loop_take(
                        &case.series,
                        case.year,
                        case.original_title.as_deref(),
                        &case.release,
                        offered(case),
                    )
                }))
                .await,
            );
        }
        takes
    }

    // Each with the same seeders, so the profile's quality preference alone ranks them.
    async fn ranked_tv_indexer(releases: &[(&str, &str)]) -> MockServer {
        let server = MockServer::start().await;
        let items: Vec<FeedItem<'_>> = releases
            .iter()
            .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
            .collect();
        mount_search(&server, None, &feed(&items), None).await;
        server
    }

    // Both acceptance passes must skip another show and keep scanning: a
    // filter that only turned the wrong candidate into "grab nothing" would
    // still starve the series whenever another show outranks it.
    #[tokio::test]
    async fn the_loop_grabs_the_series_episode_when_another_show_outranks_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series_for_release(
            &storage,
            "The Terror",
            Some(2018),
            None,
            "The.Terror.S01E01.720p.WEB-DL.x264-GRP",
        )
        .await;
        let indexer = ranked_tv_indexer(&[
            (
                "Outback Terror The Falconio Murder S01E01 1080p WEB H264-SuckMyNonFict",
                OTHER_MAGNET,
            ),
            ("The.Terror.S01E01.720p.WEB-DL.x264-GRP", RELEASE_MAGNET),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            Some(RELEASE_MAGNET.to_owned()),
            client.last_enqueued_url(),
            "the series' own episode is grabbed, not the higher-ranked other show",
        );
    }

    // The season-pack search hands the engine only the first pack-shaped
    // release, so a filter applied after that pick would lose the series' own
    // pack whenever another show's pack ranks above it.
    #[tokio::test]
    async fn the_season_pack_pass_grabs_the_series_pack_when_another_shows_pack_outranks_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series_for_release(
            &storage,
            "The Terror",
            Some(2018),
            None,
            "The.Terror.S01.720p.WEB-DL.x264-GRP",
        )
        .await;
        let indexer = ranked_season_pack_query_indexer(
            "The Terror",
            1,
            &[
                (
                    "Turning Point 9 11 and the War on Terror S01 1080p NF WEBRip DDP",
                    OTHER_MAGNET,
                ),
                ("The.Terror.S01.720p.WEB-DL.x264-GRP", RELEASE_MAGNET),
            ],
        )
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let mut grabbed = Vec::new();
        for episode in &episodes {
            grabbed.push(grabbed_rows(&storage, *episode).await);
        }
        assert_eq!(
            (1, Some(RELEASE_MAGNET.to_owned()), vec![1, 1]),
            (client.enqueued_count(), client.last_enqueued_url(), grabbed),
            "one season-pack grab of the series' own pack covering both episodes",
        );
    }

    async fn give_the_series_an_alias(storage: &Storage, title: &str, year: Option<u16>) {
        let series = storage.series().list_monitored().await.expect("series");
        let write = storage
            .series()
            .set_aliases(
                series[0].id,
                &[SeriesAlias::new(title, year).expect("alias")],
            )
            .await
            .expect("set the alias");
        assert!(
            matches!(write, AliasWrite::Saved { .. }),
            "the alias is stored: {write:?}",
        );
    }

    // MVGroup names Great Greek Myths' second season by its own title and
    // year, which only the operator's alias tells cider is the series.
    #[tokio::test]
    async fn the_loop_grabs_an_episode_named_by_the_series_alias() {
        const ILIAD: &str = "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD).await;
        give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
        let indexer = ranked_tv_indexer(&[(ILIAD, RELEASE_MAGNET)]).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            Some(RELEASE_MAGNET.to_owned()),
            client.last_enqueued_url(),
            "the release the alias names is grabbed for S02E01",
        );
    }

    #[tokio::test]
    async fn the_season_pack_pass_grabs_a_pack_named_by_the_series_alias() {
        const ILIAD_PACK: &str =
            "Great.Greek.Myths.The.Iliad.2019.S02.1080p.WEB.x264.AC3.MVGroup.org";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes =
            seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD_PACK)
                .await;
        give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
        let indexer = ranked_season_pack_query_indexer(
            "Great Greek Myths",
            2,
            &[(ILIAD_PACK, RELEASE_MAGNET)],
        )
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let mut grabbed = Vec::new();
        for episode in &episodes {
            grabbed.push(grabbed_rows(&storage, *episode).await);
        }
        assert_eq!(
            (1, Some(RELEASE_MAGNET.to_owned()), vec![1, 1]),
            (client.enqueued_count(), client.last_enqueued_url(), grabbed),
            "one grab of the pack the alias names, covering both episodes",
        );
    }

    #[tokio::test]
    async fn the_loop_grabs_no_release_extending_an_alias_or_off_its_year() {
        const ILIAD: &str = "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD).await;
        give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
        let indexer = ranked_tv_indexer(&[
            (
                "Great.Greek.Myths.The.Iliad.Retold.2019.S02E01.1080p.WEB.x264-GRP",
                RELEASE_MAGNET,
            ),
            (
                "Great.Greek.Myths.The.Iliad.2022.S02E01.1080p.WEB.x264-GRP",
                OTHER_MAGNET,
            ),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0,
            client.enqueued_count(),
            "a release adding a word to the alias, or three years off its year, is another show",
        );
    }

    #[tokio::test]
    async fn search_missing_does_not_grab_another_show_whose_title_contains_the_series_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let release = "Outback Terror The Falconio Murder S01E02 1080p WEB H264-SuckMyNonFict";
        seed_series_for_release(&storage, "The Terror", Some(2018), None, release).await;
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("list_monitored")
            .into_iter()
            .next()
            .expect("the seeded series is derived-monitored");

        super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(
            0,
            client.enqueued_count(),
            "search-missing must not grab another show's episode for The Terror",
        );
    }

    // The positive half of the identity corpus: every release production
    // imported for a series (plus the synthetic legitimate shapes) must still
    // be grabbed — a season pack by the season-pack pass as one grab (offered to
    // that pass's query alone, so a per-episode grab cannot stand in for it), a
    // release naming episodes by the per-episode pass. One naming neither a
    // single season nor an episode (a pack of several seasons) is left by both.
    #[tokio::test]
    async fn every_release_of_the_series_in_the_identity_corpus_is_grabbed() {
        let corpus = identity_corpus();
        let positives: Vec<&IdentityCase> = corpus.iter().filter(|case| case.accept).collect();
        let takes = loop_takes(&positives, |case| {
            if is_pack_shaped(&case.release) {
                Offered::ToThePackQuery
            } else {
                Offered::ToEveryQuery
            }
        })
        .await;

        let missed: Vec<String> = positives
            .iter()
            .zip(takes)
            .filter(|(case, take)| {
                if is_pack_shaped(&case.release) {
                    !take.is_one_season_pack_grab()
                } else if cider_parser::parse(&case.release).episodes.is_empty() {
                    *take != LoopTake::NOTHING
                } else {
                    take.enqueued == 0
                }
            })
            .map(|(case, take)| format!("{} -> {take:?}", case.describe()))
            .collect();
        assert!(
            missed.is_empty(),
            "{} of {} releases of the series were not grabbed:\n{}",
            missed.len(),
            positives.len(),
            missed.join("\n"),
        );
    }

    // The negative half: releases of other shows (the production wrong-show
    // grabs plus synthetic contains / extends / contradicting-qualifier shapes)
    // must never be grabbed, by either pass.
    #[tokio::test]
    async fn no_release_of_another_show_in_the_identity_corpus_is_grabbed() {
        let corpus = identity_corpus();
        let negatives: Vec<&IdentityCase> = corpus.iter().filter(|case| !case.accept).collect();
        let takes = loop_takes(&negatives, |_case| Offered::ToEveryQuery).await;

        let grabbed: Vec<String> = negatives
            .iter()
            .zip(takes)
            .filter(|(_, take)| *take != LoopTake::NOTHING)
            .map(|(case, take)| format!("{} -> {take:?}", case.describe()))
            .collect();
        assert!(
            grabbed.is_empty(),
            "{} of {} releases of another show were grabbed:\n{}",
            grabbed.len(),
            negatives.len(),
            grabbed.join("\n"),
        );
    }

    fn positive_case(release: &str) -> IdentityCase {
        identity_corpus()
            .into_iter()
            .find(|case| case.accept && case.release == release)
            .unwrap_or_else(|| panic!("{release:?} is a positive identity-corpus row"))
    }

    #[derive(Debug, PartialEq, Eq)]
    struct MultiEpisodeTake {
        release: String,
        // Enqueues after the first tick, then after the second.
        enqueued: [usize; 2],
        // Open `grab_history` rows after both ticks.
        grabs: usize,
        // Each seeded episode's `Grabbed` row count after both ticks.
        grabbed_rows: Vec<usize>,
    }

    async fn multi_episode_take(release: &str) -> MultiEpisodeTake {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, release).await;
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let mut enqueued = [0; 2];
        for (tick, secs) in [10_000, 20_000].into_iter().enumerate() {
            rss_sync_once(
                &storage,
                &dialling_cache(),
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
                no_throttle(),
                || at(secs),
            )
            .await;
            enqueued[tick] = client.enqueued_count();
        }
        MultiEpisodeTake {
            release: release.to_owned(),
            enqueued,
            grabs: storage
                .grab_history()
                .open_grabs()
                .await
                .expect("the open grabs read")
                .len(),
            grabbed_rows: grabbed_rows_of(&storage, &episodes).await,
        }
    }

    // The per-episode pass plans a sub-scope per missing episode, and each
    // one's search finds the release naming them all. The release is grabbed once
    // per tick, its coverage lands on every episode it names, and the next tick
    // leaves it alone while that grab is open.
    #[tokio::test]
    async fn a_multi_episode_release_is_grabbed_once_for_every_episode_it_names() {
        let releases = [
            ("South.Park.S23E01E02.1080p.WEB.h264-GRP", 2),
            ("South Park S23E01-E03 1080p WEB h264-GRP", 3),
            (
                "Rick and Morty / S3E1-10 of 10 [2017, BDRip 1080p] VO + Original + Sub (Rus, Eng)",
                10,
            ),
            (
                "Stranger.Things.S04. (E01-09) COMPLETE.1080p.WEBRip.x265-RARBM",
                9,
            ),
        ];
        let mut takes = Vec::with_capacity(releases.len());
        for (release, _) in releases {
            takes.push(multi_episode_take(release).await);
        }

        let once: Vec<MultiEpisodeTake> = releases
            .iter()
            .map(|&(release, episodes)| MultiEpisodeTake {
                release: release.to_owned(),
                enqueued: [1, 1],
                grabs: 1,
                grabbed_rows: vec![1; episodes],
            })
            .collect();
        assert_eq!(
            once, takes,
            "each release is grabbed once, with one Grabbed row per episode it names",
        );
    }

    // An episode the release names but the library already holds is not
    // wanted; the release is still grabbed once for the others, and the imported
    // episode gets no `Grabbed` row.
    #[tokio::test]
    async fn a_multi_episode_release_with_an_imported_episode_is_grabbed_once_for_the_rest() {
        let release = "South Park S23E01-E03 1080p WEB h264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, release).await;
        let file = storage
            .episode_files()
            .create(&cider_storage::test_util::episode_file(
                "/data/tv/South Park/Season 23/South Park - S23E01.mkv".to_owned(),
                900_000_000,
                Some(QualityTier::WebDl1080p),
                None,
                at(5_000),
            ))
            .await
            .expect("the E01 file row is created");
        storage
            .episode_files()
            .attach(file.id, &[episodes[0]])
            .await
            .expect("the E01 file attaches to E01");
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, client.enqueued_count(), "one enqueue for E02 + E03");
        assert_eq!(
            vec![0, 1, 1],
            grabbed_rows_of(&storage, &episodes).await,
            "coverage skips the imported E01",
        );
    }

    // An episode the release names but an open grab already covers is not
    // wanted; the release is grabbed once for the others, and that episode keeps
    // its open grab's one `Grabbed` row rather than gaining a second.
    #[tokio::test]
    async fn a_multi_episode_release_adds_no_row_to_an_episode_already_in_flight() {
        let release = "South Park S23E01-E03 1080p WEB h264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, release).await;
        let in_flight = "South.Park.S23E02.1080p.WEB.h264-GRP";
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-e02".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: 1,
                }),
                ..test_util::new_grab("rid-e02", in_flight, at(5_000).as_second())
            })
            .await
            .expect("the open E02 grab");
        super::record_series_grab_coverage(&storage, &[episodes[1]], grab.id, in_flight, at(5_000))
            .await
            .expect("the open grab covers E02");
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E03");
        assert_eq!(
            vec![1, 1, 1],
            grabbed_rows_of(&storage, &episodes).await,
            "E02 keeps only its open grab's row",
        );
    }

    // An episode the release names but the library has switched off is not
    // wanted, so the one grab records no row on it.
    #[tokio::test]
    async fn a_multi_episode_release_records_no_row_on_an_unmonitored_episode() {
        let release = "South Park S23E01-E03 1080p WEB h264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, release).await;
        storage
            .episodes()
            .set_monitored(episodes[1], false)
            .await
            .expect("E02 switched off");
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E03");
        assert_eq!(
            vec![1, 0, 1],
            grabbed_rows_of(&storage, &episodes).await,
            "coverage skips the unmonitored E02",
        );
    }

    #[tokio::test]
    async fn an_episode_search_does_not_grab_a_release_of_another_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_library_for(&storage, "South.Park.S23E01E02.1080p.WEB.h264-GRP").await;
        let other_season = "South.Park.S22E01E02.1080p.WEB.h264-GRP";
        let indexer = per_episode_tv_indexer(&[
            ("S23E01", other_season, RELEASE_MAGNET),
            ("S23E02", other_season, RELEASE_MAGNET),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            0,
            client.enqueued_count(),
            "an S22 release names neither S23 episode, so the per-episode search leaves it",
        );
    }

    // Coverage never marks an episode the release does not name, so a
    // missing E03 next to an `S23E01E02` grab gets no row from it.
    #[tokio::test]
    async fn a_multi_episode_release_does_not_cover_a_missing_episode_it_does_not_name() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, "South Park S23E01-E03 1080p WEB h264-GRP").await;
        let named = "South.Park.S23E01E02.1080p.WEB.h264-GRP";
        let indexer = per_episode_tv_indexer(&[
            ("S23E01", named, RELEASE_MAGNET),
            ("S23E02", named, RELEASE_MAGNET),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(1, client.enqueued_count(), "one enqueue for E01 + E02");
        assert_eq!(
            vec![1, 1, 0],
            grabbed_rows_of(&storage, &episodes).await,
            "the unnamed E03 gets no Grabbed row",
        );
    }

    async fn seed_library_for(storage: &Storage, release: &str) -> Vec<i64> {
        let case = positive_case(release);
        seed_series_for_release(
            storage,
            &case.series,
            case.year,
            case.original_title.as_deref(),
            release,
        )
        .await
    }

    async fn grabbed_rows_of(storage: &Storage, episodes: &[i64]) -> Vec<usize> {
        let mut rows = Vec::with_capacity(episodes.len());
        for &episode in episodes {
            rows.push(grabbed_rows(storage, episode).await);
        }
        rows
    }

    async fn coverage_by_grab(storage: &Storage) -> Vec<Vec<i64>> {
        let mut coverage = Vec::new();
        for grab in storage
            .grab_history()
            .list()
            .await
            .expect("grab_history lists its rows")
        {
            coverage.push(
                storage
                    .episode_history()
                    .episode_ids_for_grab(grab.id)
                    .await
                    .expect("each grab's covered episode ids read back"),
            );
        }
        coverage.sort();
        coverage
    }

    async fn tick_with_the_pack_search_held<F>(storage: &Storage, meanwhile: F) -> PackTick
    where
        F: AsyncFnOnce(&[i64]),
    {
        use wiremock::matchers::{method, path, query_param, query_param_contains};

        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(storage, 81189, &[1, 2, 3]).await;
        let pack_query = super::season_pack_query(SERIES_TITLE, 3, super::TvQueryForm::Loop);
        let Held {
            response,
            arrived,
            release,
        } = held_response(
            ResponseTemplate::new(200).set_body_string(feed(&[torznab_item(
                SEASON_PACK_TITLE,
                RELEASE_MAGNET,
                5040,
            )])),
        );
        let indexer = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("q", pack_query.text.clone()))
            .respond_with(response)
            .with_priority(1)
            .mount(&indexer)
            .await;
        for (needle, title, magnet) in [
            (
                "S03E01",
                "Breaking.Bad.S03E01.1080p.WEB-DL.x264-FLUX",
                "magnet:?xt=urn:btih:aa03e01deadbeefcafef00dba5eba11feedfaced",
            ),
            (
                "S03E02",
                "Breaking.Bad.S03E02.1080p.WEB-DL.x264-FLUX",
                "magnet:?xt=urn:btih:aa03e02deadbeefcafef00dba5eba11feedfaced",
            ),
            (
                "S03E03",
                "Breaking.Bad.S03E03.1080p.WEB-DL.x264-FLUX",
                "magnet:?xt=urn:btih:aa03e03deadbeefcafef00dba5eba11feedfaced",
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "search"))
                .and(query_param_contains("q", needle))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(feed(&[torznab_item(title, magnet, 5040)])),
                )
                .with_priority(2)
                .mount(&indexer)
                .await;
        }
        mount_search(&indexer, None, EMPTY_FEED, None).await;
        seed_indexer(storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let cache = dialling_cache();

        let interrupt = async {
            arrived.await.expect("the pack search reaches the indexer");
            meanwhile(&episodes).await;
            release
                .send(())
                .expect("the pack search is still held at the indexer");
        };
        tokio::join!(
            rss_sync_once(
                storage,
                &cache,
                &bus,
                Arc::new(ClientList::qbittorrent(1, client.clone())),
                no_throttle(),
                || at(10_000),
            ),
            interrupt,
        );
        PackTick {
            enqueued: client.enqueued_count(),
            episodes,
        }
    }

    async fn per_episode_tv_indexer(releases: &[(&str, &str, &str)]) -> MockServer {
        use wiremock::matchers::{method, path, query_param, query_param_contains};
        use wiremock::{Mock, ResponseTemplate};
        let server = MockServer::start().await;
        for (needle, title, magnet) in releases {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "search"))
                .and(query_param_contains("q", *needle))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(feed(&[torznab_item(title, magnet, 5040)])),
                )
                .with_priority(1)
                .mount(&server)
                .await;
        }
        mount_search(&server, None, EMPTY_FEED, None).await;
        server
    }

    // Answers only the season-pack pass's query with `release` and every other search with an empty channel, so a grab of `release` can only be the season-pack pass's.
    async fn season_pack_query_indexer(
        series_title: &str,
        season: u16,
        release: &str,
    ) -> MockServer {
        ranked_season_pack_query_indexer(series_title, season, &[(release, RELEASE_MAGNET)]).await
    }

    async fn ranked_season_pack_query_indexer(
        series_title: &str,
        season: u16,
        releases: &[(&str, &str)],
    ) -> MockServer {
        let pack_query = super::season_pack_query(series_title, season, super::TvQueryForm::Loop);
        let server = MockServer::start().await;
        let items: Vec<FeedItem<'_>> = releases
            .iter()
            .map(|&(title, magnet)| torznab_item(title, magnet, 5040))
            .collect();
        mount_search(
            &server,
            Some(pack_query.text.as_str()),
            &feed(&items),
            Some(1),
        )
        .await;
        mount_search(&server, None, EMPTY_FEED, None).await;
        server
    }

    // A single-episode release still covers only the episode it
    // names, so neighbouring episodes each get their own grab.
    #[tokio::test]
    async fn single_episode_releases_each_cover_only_their_own_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[7, 8]).await;
        let indexer = per_episode_tv_indexer(&[
            ("S03E07", RELEASE_TITLE, RELEASE_MAGNET),
            (
                "S03E08",
                "Breaking.Bad.S03E08.1080p.WEB-DL.x264-FLUX",
                OTHER_MAGNET,
            ),
        ])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(2, metrics.grabbed, "one grab per episode");
        assert_eq!(2, client.enqueued_count(), "one enqueue per episode");
        assert_eq!(
            vec![vec![episodes[0]], vec![episodes[1]]],
            coverage_by_grab(&storage).await,
            "each grab covers only the episode its release names",
        );
    }

    // A title spelling out its episode names that one episode, so its
    // grab covers E05 alone rather than every wanted episode of the season.
    #[tokio::test]
    async fn a_spelled_season_and_episode_release_covers_only_its_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_series(&storage, 81189, &[4, 5, 6]).await;
        let indexer = per_episode_tv_indexer(&[(
            "S03E05",
            "Breaking Bad (Season 3, Episode 5) 1080p WEB-DL x264-FLUX",
            RELEASE_MAGNET,
        )])
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        assert_eq!(
            vec![vec![episodes[1]]],
            coverage_by_grab(&storage).await,
            "the grab covers only the E05 its title names",
        );
    }

    // Search-missing asks the same wanted gate, so a
    // multi-episode release is grabbed once there too.
    #[tokio::test]
    async fn search_missing_grabs_a_multi_episode_release_once() {
        let release = "South.Park.S23E01E02.1080p.WEB.h264-GRP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        let episodes = seed_library_for(&storage, release).await;
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();
        let series = storage
            .series()
            .list_monitored()
            .await
            .expect("the monitored series list reads back")
            .into_iter()
            .next()
            .expect("the seeded series is monitored");

        let summary = super::search_series_missing_now(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            None,
            &series,
            at(10_000),
        )
        .await;

        assert_eq!(1, summary.grabbed, "one grab for both episodes");
        assert_eq!(1, client.enqueued_count(), "one enqueue for both episodes");
        assert_eq!(
            vec![1, 1],
            grabbed_rows_of(&storage, &episodes).await,
            "the one grab records a Grabbed row on each episode it names",
        );
    }

    // The per-row switches, without the season cascade.
    async fn set_monitoring(storage: &Storage, episodes: &[(i64, bool)]) {
        for series in storage
            .series()
            .list(&SeriesFilter::default())
            .await
            .expect("series")
        {
            for season in storage
                .seasons()
                .by_series(series.id)
                .await
                .expect("seasons")
            {
                cider_test_support::fault::set_season_flag_alone(storage, season.id, false).await;
            }
        }
        for &(episode_id, monitored) in episodes {
            storage
                .episodes()
                .set_monitored(episode_id, monitored)
                .await
                .expect("episode flag");
        }
    }

    #[tokio::test]
    async fn an_episode_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
        let indexer = tv_newznab_mock("Series.S01E01.1080p.WEB-DL", RELEASE_MAGNET).await;

        let landed = grab_completing_before_it_is_recorded(1, &indexer).await;

        assert_eq!(
            (vec![Some(landed.grab_id)], GrabStatus::Imported),
            (landed.links, landed.status),
        );
    }

    #[tokio::test]
    async fn a_season_pack_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
        let indexer = season_pack_query_indexer("Series", 1, "Series.S01.1080p.WEB-DL").await;

        let landed = grab_completing_before_it_is_recorded(2, &indexer).await;

        assert_eq!(
            (vec![Some(landed.grab_id); 2], GrabStatus::Imported),
            (landed.links, landed.status),
        );
    }

    struct Landed {
        grab_id: i64,
        links: Vec<Option<i64>>,
        status: GrabStatus,
    }

    // A TV import tick lands after that hand-over and before the grab records its row.
    async fn grab_completing_before_it_is_recorded(count: u16, indexer: &MockServer) -> Landed {
        let (storage, _series_id, _episodes, _dirs) = crate::tv::test::seeded_tv(count).await;
        let (bus, _disp) = quiet_bus();
        seed_indexer(&storage, "primary", indexer).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Series.S01.1080p.WEB-DL");
        std::fs::create_dir_all(&release).expect("mkdir release");
        for number in 1..=count {
            std::fs::write(
                release.join(format!("Series.S01E{number:02}.1080p.WEB-DL.mkv")),
                b"fake mkv bytes",
            )
            .expect("write episode");
        }
        // The fake hands its first enqueue the handle `hash-1`.
        let client = FakeDownloadClient::new();
        client.add_completed("hash-1", "Series.S01.1080p.WEB-DL", release);
        let collaborators = crate::tv::test::tv_collaborators(&storage);
        let (tick_collaborators, tick_client) = (Arc::clone(&collaborators), client.clone());
        client.after_enqueue(move || {
            let (collaborators, client) = (Arc::clone(&tick_collaborators), tick_client.clone());
            async move {
                crate::tv::import_completed_with_client(&collaborators, 1, &client)
                    .await
                    .expect("import tick inside the grab");
            }
        });

        let metrics = rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;
        assert_eq!(1, metrics.grabbed, "the tick grabs the release once");
        crate::tv::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("the next import tick");

        let grab = storage
            .grab_history()
            .by_external_id("hash-1")
            .await
            .expect("grab lookup")
            .expect("grab row");
        let links = file_grab_links(&storage, FileTable::Episode)
            .await
            .into_iter()
            .map(|link| link.grab_id)
            .collect();
        storage.close().await;
        Landed {
            grab_id: grab.id,
            links,
            status: grab.status,
        }
    }

    #[tokio::test]
    async fn an_episode_grab_admits_no_import_tick_until_its_coverage_is_recorded() {
        let SeededSeries {
            storage,
            series,
            episodes,
            _dirs,
        } = seeded_series_rows(1).await;
        let (bus, _disp) = quiet_bus();
        let client = FakeDownloadClient::new();
        let probe = RegistrationProbe::spawn(&storage, &client);

        grab_series_release(
            &storage,
            &bus,
            &dialling_cache(),
            &ClientList::qbittorrent(1, client.clone()),
            &series,
            &GrabRelease::from(&pack_candidate(
                "episode",
                "Series.S01E01.1080p.WEB-DL",
                false,
            )),
            GrabbedBy::Cider,
            at(10_000),
            Some(SeasonCoverage::one(
                1,
                episodes.into_iter().take(1).collect(),
            )),
        )
        .await
        .expect("grab");

        assert!(
            !probe.admitted_before_return().await,
            "no import tick settles between the grab row and its episode coverage",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_pack_grab_admits_no_import_tick_until_its_coverage_is_recorded() {
        let SeededSeries {
            storage,
            series,
            episodes,
            _dirs,
        } = seeded_series_rows(2).await;
        let (bus, _disp) = quiet_bus();
        let client = FakeDownloadClient::new();
        let probe = RegistrationProbe::spawn(&storage, &client);

        grab_series_release(
            &storage,
            &bus,
            &dialling_cache(),
            &ClientList::qbittorrent(1, client.clone()),
            &series,
            &GrabRelease::from(&pack_candidate("pack", "Series.S01.1080p.WEB-DL", false)),
            GrabbedBy::Cider,
            at(10_000),
            Some(SeasonCoverage::one(1, episodes)),
        )
        .await
        .expect("grab");

        assert!(
            !probe.admitted_before_return().await,
            "no import tick settles between the pack's grab row and its episode coverage",
        );
        storage.close().await;
    }

    struct SeededSeries {
        storage: Storage,
        series: Series,
        episodes: Vec<Episode>,
        _dirs: (TempDir, TempDir),
    }

    async fn seeded_series_rows(count: u16) -> SeededSeries {
        let (storage, series_id, _episode_ids, dirs) = crate::tv::test::seeded_tv(count).await;
        let series = storage
            .series()
            .by_id(series_id)
            .await
            .expect("series lookup")
            .expect("series row");
        let episodes = storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("episode rows");
        SeededSeries {
            storage,
            series,
            episodes,
            _dirs: dirs,
        }
    }

    // The TV loop's claim reads the grab's per-episode coverage as its scope, so a tick settling in that span judges the grab as covering no episode.
    struct RegistrationProbe {
        returned: Arc<AtomicBool>,
        admitted: tokio::task::JoinHandle<bool>,
    }

    impl RegistrationProbe {
        fn spawn(storage: &Storage, client: &FakeDownloadClient) -> Self {
            let returned = Arc::new(AtomicBool::new(false));
            let (storage, client, grab_returned) =
                (storage.clone(), client.clone(), Arc::clone(&returned));
            let admitted = tokio::spawn(async move {
                loop {
                    if grab_returned.load(Ordering::SeqCst) {
                        return false;
                    }
                    if client.enqueued_count() > 0 && storage.try_settled_grabs().is_some() {
                        return true;
                    }
                    tokio::task::yield_now().await;
                }
            });
            Self { returned, admitted }
        }

        async fn admitted_before_return(self) -> bool {
            self.returned.store(true, Ordering::SeqCst);
            self.admitted.await.expect("probe task")
        }
    }

    // Two indexers list one release; the merged candidate keeps the link of the
    // copy that answered first, and its grab must go by that copy's indexer: the
    // label classifies the link, picks the cookie tracker the `.torrent` fetch
    // goes through, and is recorded on the grab.
    #[tokio::test]
    async fn a_merged_episode_release_is_grabbed_under_the_indexer_serving_its_link() {
        use std::time::Duration;

        use wiremock::matchers::{method, path, query_param};

        const ALPHA_MAGNET: &str = "magnet:?xt=urn:btih:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
        const BETA_MAGNET: &str = "magnet:?xt=urn:btih:b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

        async fn serving(link: &str, delay: Duration, published: Timestamp) -> MockServer {
            let body = feed(&[FeedItem {
                kind: None,
                pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC))
                    .expect("an rfc 2822 date"),
                seeders: Some(150),
                ..torznab_item(RELEASE_TITLE, link, 5040)
            }]);
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "search"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(body)
                        .set_delay(delay),
                )
                .mount(&server)
                .await;
            server
        }

        let TestStorage { storage, dir: _dir } = storage().await;
        let (bus, _disp) = quiet_bus();
        seed_series(&storage, 81189, &[7]).await;
        let published = Timestamp::now();
        // `alpha` is stored first (the lower id) and answers last, so the kept
        // link is `beta`'s.
        let alpha = serving(ALPHA_MAGNET, Duration::from_secs(2), published).await;
        let beta = serving(BETA_MAGNET, Duration::ZERO, published).await;
        seed_indexer(&storage, "alpha", &alpha).await;
        seed_indexer(&storage, "beta", &beta).await;
        let client = FakeDownloadClient::new();

        rss_sync_once(
            &storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
            no_throttle(),
            || at(10_000),
        )
        .await;

        let pushed = client.last_enqueued_url().expect("the episode is grabbed");
        let served_by = match pushed.as_str() {
            ALPHA_MAGNET => "alpha",
            BETA_MAGNET => "beta",
            other => panic!("unexpected link pushed: {other}"),
        };
        let grabs = storage.grab_history().list().await.expect("grab rows");
        assert_eq!(
            vec![Some(served_by.to_owned())],
            grabs
                .into_iter()
                .map(|grab| grab.indexer)
                .collect::<Vec<_>>(),
            "the grab pushed {served_by}'s link, so it must go by {served_by}'s label",
        );
    }

    #[tokio::test]
    async fn a_span_release_taken_as_a_pack_is_not_grabbed_again_by_the_span_pass() {
        const SPAN_TITLE: &str = "Breaking.Bad.S03-S04.1080p.BluRay.x264-GROUP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let season_three = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: 1,
                number: 4,
                monitored: true,
            })
            .await
            .expect("season 4");
        let mut season_four = Vec::new();
        for number in [1, 2] {
            season_four.push(
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id: 1,
                        season_id: season.id,
                        number,
                        absolute_number: None,
                        title: Some(format!("Four {number}")),
                        aired_at: Some(at(1_000)),
                        monitored: true,
                    })
                    .await
                    .expect("season 4 episode")
                    .id,
            );
        }
        for _ in 0..4 {
            storage
                .seasons()
                .note_search_cycle(&[season.id], SearchCycle::Empty)
                .await
                .expect("count an empty cycle");
        }
        let server = MockServer::start().await;
        let body = feed(&[torznab_item(SPAN_TITLE, RELEASE_MAGNET, 5040)]);
        mount_search(&server, None, &body, None).await;
        seed_indexer(&storage, "primary", &server).await;
        let client = FakeDownloadClient::new();

        let metrics = span_tick(&storage, &client).await;

        let mut rows = Vec::new();
        for id in season_three.iter().chain(&season_four) {
            rows.push(grabbed_rows(&storage, *id).await);
        }
        assert_eq!(
            (1, 1, vec![1, 1, 1, 1, 1]),
            (metrics.grabbed, client.enqueued_count(), rows),
            "the S03-S04 release is grabbed once and its one grab covers seasons 3 and 4",
        );
    }

    #[tokio::test]
    async fn a_span_release_grabbed_by_the_pack_pass_covers_every_season_it_spans() {
        const SPAN_TITLE: &str = "Breaking.Bad.S03-S04.1080p.BluRay.x264-GROUP";
        let TestStorage { storage, dir: _dir } = storage().await;
        let season_three = seed_series(&storage, 81189, &[1, 2, 3]).await;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: 1,
                number: 4,
                monitored: true,
            })
            .await
            .expect("season 4");
        let season_four = storage
            .episodes()
            .create(&NewEpisode {
                series_id: 1,
                season_id: season.id,
                number: 1,
                absolute_number: None,
                title: Some("Four 1".to_owned()),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("season 4 episode")
            .id;
        let indexer = season_pack_query_indexer(SERIES_TITLE, 3, SPAN_TITLE).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let client = FakeDownloadClient::new();

        let metrics = span_tick(&storage, &client).await;

        let mut rows = Vec::new();
        for id in season_three.iter().chain(std::iter::once(&season_four)) {
            rows.push(grabbed_rows(&storage, *id).await);
        }
        assert_eq!(
            (1, 1, vec![1, 1, 1, 1]),
            (metrics.grabbed, client.enqueued_count(), rows),
            "the season 3 pack search takes the S03-S04 release, and its grab covers the season 4 episode too",
        );
    }

    #[tokio::test]
    async fn a_picked_span_release_covers_its_seasons_though_nothing_is_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let seeded = seed_span_series(&storage, 0).await;
        for id in std::iter::once(seeded.season_two).chain(seeded.season_three.iter().copied()) {
            storage
                .episodes()
                .set_monitored(id, false)
                .await
                .expect("unmonitor");
        }

        let pack = super::release_coverage(&storage, 1, SEASON_PACK_TITLE)
            .await
            .expect("pack coverage")
            .expect("the pack names a season")
            .ids();
        let span =
            super::release_coverage(&storage, 1, "Breaking.Bad.S02-S03.1080p.BluRay.x264-GROUP")
                .await
                .expect("span coverage")
                .expect("the title spans seasons")
                .ids();

        assert_eq!(
            seeded
                .season_three
                .iter()
                .copied()
                .collect::<BTreeSet<i64>>(),
            pack.iter().copied().collect::<BTreeSet<i64>>(),
            "a picked S03 pack covers season 3 though nothing is monitored",
        );
        assert_eq!(
            std::iter::once(seeded.season_two)
                .chain(seeded.season_three.iter().copied())
                .collect::<BTreeSet<i64>>(),
            span.into_iter().collect::<BTreeSet<i64>>(),
            "a picked S02-S03 release covers every episode of seasons 2 and 3 though nothing is monitored, as the S03 pack pick covers season 3",
        );
    }

    #[tokio::test]
    async fn a_picked_complete_series_release_covers_every_regular_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let seeded = seed_span_series(&storage, 0).await;
        let specials = storage
            .seasons()
            .create(&NewSeason {
                series_id: 1,
                number: 0,
                monitored: false,
            })
            .await
            .expect("specials season");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: 1,
                season_id: specials.id,
                number: 1,
                absolute_number: None,
                title: Some("A Special".to_owned()),
                aired_at: Some(at(1_000)),
                monitored: false,
            })
            .await
            .expect("special episode");
        storage
            .episodes()
            .set_monitored(seeded.season_two, false)
            .await
            .expect("unmonitor");

        let covered = super::release_coverage(
            &storage,
            1,
            "Breaking.Bad.The.Complete.Series.1080p.BluRay.x264-GROUP",
        )
        .await
        .expect("covered")
        .expect("a complete series spans every regular season");

        assert_eq!(
            (
                vec![2, 3],
                std::iter::once(seeded.season_two)
                    .chain(seeded.season_three)
                    .collect::<Vec<_>>()
            ),
            (
                covered.seasons.keys().copied().collect::<Vec<_>>(),
                covered.ids()
            ),
            "a picked complete series covers every episode of every regular season, monitored or not, and no special",
        );
    }

    // Great Greek Myths as TMDB numbers it; ROKU and MVGroup number its
    // releases otherwise and write the episode title after the number.
    const GREAT_GREEK_MYTHS: [(u16, u16, &str); 5] = [
        (1, 3, "Prometheus, The Rebel of Olympus"),
        (1, 4, "Hades, A Reluctant King"),
        (1, 6, "Apollo, Shadow and Light"),
        (1, 11, "Psyche, Beauty and the Beast"),
        (2, 1, "The Apple of Discord"),
    ];
    const ROKU_HADES: &str =
        "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264";
    const ROKU_PROMETHEUS: &str = "Great.Greek.Myths.2015.S01E06.Prometheus.The.Rebel.of.Olympus.1080p.ROKU.WEB-DL.AAC2.0.H.264";
    const MVGROUP_PSYCHE: &str =
        "Great.Greek.Myths.S02E01.Psyche.Beauty.and.the.Beast.1080p.WEB.x264.AC3.MVGroup.org";

    // Every `GREAT_GREEK_MYTHS` episode, aired, monitored only when `wanted`
    // names it; its id by season and number.
    async fn seed_great_greek_myths(
        storage: &Storage,
        wanted: &[(u16, u16)],
    ) -> HashMap<(u16, u16), i64> {
        let placement = Placement::seed(storage, "/data/tv-ggm", hd_profile()).await;
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2015),
                status: SeriesStatus::Ended,
                ..test_util::new_series(318_970, "Great Greek Myths", placement)
            })
            .await
            .expect("series");
        let mut seasons: HashMap<u16, i64> = HashMap::new();
        let mut ids = HashMap::new();
        for (season, number, title) in GREAT_GREEK_MYTHS {
            let monitored = wanted.contains(&(season, number));
            let season_id = if let Some(&id) = seasons.get(&season) {
                id
            } else {
                let id = storage
                    .seasons()
                    .create(&NewSeason {
                        series_id: series.id,
                        number: season,
                        monitored,
                    })
                    .await
                    .expect("season")
                    .id;
                seasons.insert(season, id);
                id
            };
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id,
                    number,
                    absolute_number: None,
                    title: Some(title.to_owned()),
                    aired_at: Some(at(1_000)),
                    monitored,
                })
                .await
                .expect("episode");
            ids.insert((season, number), episode.id);
        }
        ids
    }

    async fn great_greek_myths_tick(storage: &Storage, release: &str) -> TickMetrics {
        let (bus, _disp) = quiet_bus();
        let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
        seed_indexer(storage, "primary", &indexer).await;
        rss_sync_once(
            storage,
            &dialling_cache(),
            &bus,
            Arc::new(ClientList::qbittorrent(1, FakeDownloadClient::new())),
            no_throttle(),
            || at(10_000),
        )
        .await
    }

    #[tokio::test]
    async fn the_loop_grabs_no_release_whose_title_names_another_episode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_great_greek_myths(&storage, &[(1, 3)]).await;

        let metrics = great_greek_myths_tick(&storage, ROKU_HADES).await;

        assert_eq!(
            (0, 0),
            (
                metrics.grabbed,
                grabbed_rows(&storage, episodes[&(1, 3)]).await
            ),
            "ROKU's S01E03 is Hades, cider's E04, so E03 grabs nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_grabs_no_release_whose_title_is_an_episode_of_another_season() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_great_greek_myths(&storage, &[(2, 1)]).await;

        let metrics = great_greek_myths_tick(&storage, MVGROUP_PSYCHE).await;

        assert_eq!(
            (0, 0),
            (
                metrics.grabbed,
                grabbed_rows(&storage, episodes[&(2, 1)]).await
            ),
            "MVGroup's S02E01 is Psyche, cider's S01E11, so S02E01 grabs nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_grab_of_the_episode_a_title_names_covers_that_episode_alone() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_great_greek_myths(&storage, &[(1, 3), (1, 6)]).await;

        let metrics = great_greek_myths_tick(&storage, ROKU_PROMETHEUS).await;

        assert_eq!(
            (1, 1, 0),
            (
                metrics.grabbed,
                grabbed_rows(&storage, episodes[&(1, 3)]).await,
                grabbed_rows(&storage, episodes[&(1, 6)]).await,
            ),
            "ROKU's S01E06 is Prometheus, cider's E03: E03 grabs it and E06, which it numbers, is not covered",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_pick_covers_the_episode_its_title_names() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episodes = seed_great_greek_myths(&storage, &[]).await;

        let covered = super::release_coverage(&storage, 1, ROKU_PROMETHEUS)
            .await
            .expect("covered")
            .expect("the title names an episode");

        assert_eq!(
            vec![episodes[&(1, 3)]],
            covered.ids(),
            "the picked S01E06 Prometheus covers cider's E03, not E06",
        );
        storage.close().await;
    }
}
