//! What a grab of a series release covers, and the grab itself, recorded on
//! every episode it covers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use jiff::Timestamp;

use cider_core::{
    Episode, EpisodeHistoryKind, EpisodeIndex, GrabTargetKind, SeasonAirDates, SeasonNumbers,
    Series,
};
use cider_download::FileSelection;
use cider_events::{EpisodeGrabbed, Event, EventBus};
use cider_import::ImportError;
use cider_search::{
    AdapterCache, GrabRelease, PushRequest, PushTarget, ReleaseView, SearchService,
};
use cider_storage::{
    GrabClaim, GrabRecord, GrabTarget, GrabbedBy, NewEpisodeHistory, Storage, StorageError,
};

use super::acquisition;
use super::plan;
use crate::acquire;
use crate::acquire::ClientRouter;

/// What a series is searched and grabbed through: the store, the bus a grab is
/// announced on, the shared adapters and the clients a release is routed over.
#[derive(Clone)]
pub struct SeriesGrabs {
    storage: Storage,
    adapter_cache: AdapterCache,
    events: EventBus,
    router: Arc<dyn ClientRouter>,
}

impl SeriesGrabs {
    pub const fn new(
        storage: Storage,
        adapter_cache: AdapterCache,
        events: EventBus,
        router: Arc<dyn ClientRouter>,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            events,
            router,
        }
    }

    pub const fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn search_service(&self) -> SearchService<'_> {
        SearchService::new(&self.storage, self.adapter_cache.clone())
    }

    pub fn router(&self) -> &dyn ClientRouter {
        self.router.as_ref()
    }

    // The one grab row back-links the `Grabbed` row of every episode it covers, so
    // the open-grab freeze gate joins each through to its status. A release with
    // no coverage (a title naming no season) downloads whole for the series.
    pub async fn grab(
        &self,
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
            let pushed = self
                .search_service()
                .push_release(
                    PushRequest {
                        release,
                        fetch_by_label: true,
                        target,
                        by,
                        hint: None,
                        nzb: None,
                    },
                    self.router(),
                    now.as_second(),
                )
                .await
                .map_err(acquire::map_push_error)?;
            if let Some(covered) = &covered {
                record_series_grab_coverage(
                    &self.storage,
                    covered,
                    pushed.grab.id,
                    &release.title,
                    now,
                )
                .await?;
            }
            pushed.grab
        };
        if let Some(coverage) = coverage {
            coverage.announce(&self.events, series, &release.title);
        }
        Ok(grab)
    }
}

// One rule for a missing episode's grab and a better copy's alike: the episode
// and every sibling its release names (`is_sibling`) that is still missing, or
// held and improved by this release. One left out would be searched on its own
// and the same release pushed again for it.
pub async fn episode_coverage<F>(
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
    let improved: Vec<Episode> = plan::load_better_copies(storage, series, now)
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

pub struct SeasonCoverage {
    seasons: BTreeMap<u16, Vec<Episode>>,
}

impl SeasonCoverage {
    pub fn one(season: u16, episodes: Vec<Episode>) -> Self {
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

    pub fn ids(&self) -> Vec<i64> {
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

pub async fn span_coverage<F>(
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

pub async fn record_series_grab_coverage(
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
pub async fn release_coverage(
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
pub async fn claim_siblings<'storage>(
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

#[cfg(test)]
mod test;
