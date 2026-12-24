//! What a visit of a series searches for: its missing episodes, the seasons
//! searched as one pack or together as a span, or the held episodes that may
//! take a better copy.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;

use cider_core::{
    BetterCopy, Episode, EpisodeIndex, LeafWant, LibraryState, QualityProfile,
    SEASON_PACK_MIN_EPISODES, SPAN_FALLBACK_EMPTY_CYCLES, SeasonAirDates, SeasonNumbers, Series,
};
use cider_import::{ImportError, settle};
use cider_search::ReleaseView;
use cider_storage::{EpisodeWithFile, Storage};

use crate::acquire::strategy;

pub struct SpanSeason {
    pub number: u16,
    pub missing: Vec<Episode>,
}

pub struct SyncInputs {
    pub profile: QualityProfile,
    episodes: Vec<EpisodeWithFile>,
    // Per-episode grab candidates: monitored, file-less, already aired.
    pub missing: Vec<Episode>,
    pub air_dates: SeasonAirDates,
    // Read once, so the per-episode query and grabbed event carry the real `SxxEyy` without a per-episode season re-query.
    pub seasons: SeasonNumbers,
    // An episode whose grab has since imported or failed is absent, so it re-opens for search.
    already_grabbed: HashSet<i64>,
    empty_cycles: HashMap<i64, u32>,
}

impl SyncInputs {
    pub fn episode_index(&self) -> EpisodeIndex {
        EpisodeIndex::of_series(&self.seasons, self.episodes.iter().map(|row| &row.episode))
    }

    pub fn pack_seasons(&self, now: Timestamp) -> Vec<(u16, Vec<Episode>)> {
        pack_eligible_seasons(
            &self.episodes,
            &self.air_dates,
            &self.seasons,
            &self.already_grabbed,
            &self.empty_cycles,
            now,
        )
    }

    pub fn span_seasons(&self, now: Timestamp) -> Vec<SpanSeason> {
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

    pub fn wants_episode(&self, episode_id: i64) -> bool {
        !self.already_grabbed.contains(&episode_id)
            && self.missing.iter().any(|episode| episode.id == episode_id)
    }
}

// What one visit of a series seeks: its missing episodes, or copies better
// than the files its held episodes keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seeking {
    Missing,
    BetterCopies,
}

#[derive(Debug)]
pub struct SeriesVisit {
    pub series: Series,
    pub seeking: Seeking,
}

// The held episodes of a series the loop seeks a better copy of.
pub struct HeldEpisodes {
    pub profile: QualityProfile,
    pub seasons: SeasonNumbers,
    pub index: EpisodeIndex,
    // Monitored, aired, holding a file and no open grab, each with the better
    // copy the files backing it may take.
    pub better: Vec<(Episode, BetterCopy)>,
}

impl HeldEpisodes {
    pub fn improved_by(self, release: &ReleaseView) -> impl Iterator<Item = Episode> + use<'_> {
        self.better
            .into_iter()
            .filter(|(_, better)| strategy::is_better_copy(better, release))
            .map(|(episode, _)| episode)
    }

    pub fn seeks(&self, episode_id: i64, better: &BetterCopy) -> bool {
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
pub async fn load_better_copies(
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
pub async fn load_sync_inputs(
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
