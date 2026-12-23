//! A seedable [`SeriesLibrary`] for route tests: empty by default, with
//! builders for the rows, answers, refusals and gates a test needs and
//! accessors for the calls it records.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{Episode, EpisodeHistory, Season, Series, SeriesAlias, SeriesCandidate};
use cider_import::ImportError;
use cider_search::{GrabRelease, IndexerFailureView, ReleaseSearchView, ReleaseView};
use cider_storage::{AliasRefusal, AliasWrite, EpisodeWithFile, SeriesFilter};

use crate::series_routes::port::{
    AddSeries, CalendarEntry, SearchScope, SeriesDetail, SeriesLibrary, SeriesPatch, SeriesRefresh,
    SeriesWithCounts,
};

/// The `(start, end, monitored_only)` window of a `calendar` call.
pub type CalendarCall = (Timestamp, Timestamp, bool);

#[derive(Default)]
pub struct FakeSeriesLibrary {
    series: Mutex<HashMap<i64, Series>>,
    list_counts: Mutex<HashMap<i64, (u32, u32)>>,
    details: Mutex<HashMap<i64, SeriesDetail>>,
    candidates: Mutex<Vec<SeriesCandidate>>,
    add_result: Mutex<Option<Series>>,
    last_add: Mutex<Option<AddSeries>>,
    last_update: Mutex<Option<(i64, SeriesPatch)>>,
    history: Mutex<HashMap<i64, Vec<EpisodeHistory>>>,
    seasons: Mutex<HashMap<(i64, u16), Season>>,
    last_season_toggle: Mutex<Option<(i64, u16, bool)>>,
    last_delete: Mutex<Option<(i64, bool)>>,
    episodes: Mutex<HashMap<(i64, i64), Episode>>,
    last_episode_toggle: Mutex<Option<(i64, i64, bool)>>,
    episode_list: Mutex<HashMap<i64, Vec<EpisodeWithFile>>>,
    releases: Mutex<Vec<ReleaseView>>,
    failures: Mutex<Vec<IndexerFailureView>>,
    last_search_scope: Mutex<Option<SearchScope>>,
    calendar: Mutex<Vec<CalendarEntry>>,
    last_calendar: Mutex<Option<CalendarCall>>,
    grabbed: Mutex<Vec<(i64, Option<i64>, GrabRelease)>>,
    grab_refusal: Mutex<Option<String>>,
    copy_downloading: Mutex<bool>,
    refresh_counts: Mutex<(usize, usize)>,
    alias_refusal: Mutex<Option<AliasRefusal>>,
    // A search-missing waits for a permit; each start and end is reported as `search 7`, `done 7`.
    search_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    search_failing: Mutex<bool>,
    steps: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
}

impl FakeSeriesLibrary {
    #[must_use]
    pub fn gate_searches(self, gate: Arc<tokio::sync::Semaphore>) -> Self {
        *self.search_gate.lock().expect("lock") = Some(gate);
        self
    }
    #[must_use]
    pub fn fail_searches(self) -> Self {
        *self.search_failing.lock().expect("lock") = true;
        self
    }
    #[must_use]
    pub fn report_steps(self, steps: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        *self.steps.lock().expect("lock") = Some(steps);
        self
    }
    fn step(&self, step: String) {
        if let Some(steps) = self.steps.lock().expect("lock").as_ref() {
            steps.send(step).expect("the test still listens");
        }
    }
    #[must_use]
    pub fn seed_series(self, series: Series) -> Self {
        self.series.lock().expect("lock").insert(series.id, series);
        self
    }
    #[must_use]
    pub fn seed_refresh_counts(self, new_seasons: usize, new_episodes: usize) -> Self {
        *self.refresh_counts.lock().expect("lock") = (new_seasons, new_episodes);
        self
    }
    #[must_use]
    pub fn seed_list_counts(self, series_id: i64, downloaded: u32, total: u32) -> Self {
        self.list_counts
            .lock()
            .expect("lock")
            .insert(series_id, (downloaded, total));
        self
    }
    #[must_use]
    pub fn seed_detail(self, detail: SeriesDetail) -> Self {
        self.details
            .lock()
            .expect("lock")
            .insert(detail.series.id, detail);
        self
    }
    #[must_use]
    pub fn seed_candidates(self, candidates: Vec<SeriesCandidate>) -> Self {
        *self.candidates.lock().expect("lock") = candidates;
        self
    }
    #[must_use]
    pub fn seed_add_result(self, series: Series) -> Self {
        *self.add_result.lock().expect("lock") = Some(series);
        self
    }
    #[must_use]
    pub fn seed_history(self, series_id: i64, rows: Vec<EpisodeHistory>) -> Self {
        self.history.lock().expect("lock").insert(series_id, rows);
        self
    }
    #[must_use]
    pub fn seed_season(self, series_id: i64, number: u16, season: Season) -> Self {
        self.seasons
            .lock()
            .expect("lock")
            .insert((series_id, number), season);
        self
    }
    #[must_use]
    pub fn seed_episode(self, series_id: i64, episode_id: i64, episode: Episode) -> Self {
        self.episodes
            .lock()
            .expect("lock")
            .insert((series_id, episode_id), episode);
        self
    }
    #[must_use]
    pub fn seed_episode_list(self, series_id: i64, rows: Vec<EpisodeWithFile>) -> Self {
        self.episode_list
            .lock()
            .expect("lock")
            .insert(series_id, rows);
        self
    }
    #[must_use]
    pub fn seed_releases(self, releases: Vec<ReleaseView>) -> Self {
        *self.releases.lock().expect("lock") = releases;
        self
    }
    #[must_use]
    pub fn seed_failures(self, failures: Vec<IndexerFailureView>) -> Self {
        *self.failures.lock().expect("lock") = failures;
        self
    }
    #[must_use]
    pub fn seed_calendar(self, entries: Vec<CalendarEntry>) -> Self {
        *self.calendar.lock().expect("lock") = entries;
        self
    }
    #[must_use]
    pub fn refuse_aliases(self, refusal: AliasRefusal) -> Self {
        *self.alias_refusal.lock().expect("lock") = Some(refusal);
        self
    }
    #[must_use]
    pub fn refuse_grabs(self, detail: String) -> Self {
        *self.grab_refusal.lock().expect("lock") = Some(detail);
        self
    }
    #[must_use]
    pub fn refuse_grabs_as_downloading(self) -> Self {
        *self.copy_downloading.lock().expect("lock") = true;
        self
    }
    pub fn grabbed(&self) -> Vec<(i64, Option<i64>, GrabRelease)> {
        self.grabbed.lock().expect("lock").clone()
    }
    pub fn last_add(&self) -> Option<AddSeries> {
        *self.last_add.lock().expect("lock")
    }
    pub fn last_update(&self) -> Option<(i64, SeriesPatch)> {
        self.last_update.lock().expect("lock").clone()
    }
    pub fn last_delete(&self) -> Option<(i64, bool)> {
        *self.last_delete.lock().expect("lock")
    }
    pub fn last_season_toggle(&self) -> Option<(i64, u16, bool)> {
        *self.last_season_toggle.lock().expect("lock")
    }
    pub fn last_episode_toggle(&self) -> Option<(i64, i64, bool)> {
        *self.last_episode_toggle.lock().expect("lock")
    }
    pub fn last_search_scope(&self) -> Option<SearchScope> {
        *self.last_search_scope.lock().expect("lock")
    }
    pub fn last_calendar(&self) -> Option<CalendarCall> {
        *self.last_calendar.lock().expect("lock")
    }
    /// The aliases stored on series `id`; panics when no such series is seeded.
    pub fn aliases(&self, id: i64) -> Vec<SeriesAlias> {
        self.series.lock().expect("lock")[&id].aliases.clone()
    }
}

#[async_trait]
impl SeriesLibrary for FakeSeriesLibrary {
    async fn lookup(
        &self,
        _query: &str,
        _year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, ImportError> {
        Ok(self.candidates.lock().expect("lock").clone())
    }

    async fn add(&self, request: &AddSeries, _now: Timestamp) -> Result<Series, ImportError> {
        *self.last_add.lock().expect("lock") = Some(*request);
        self.add_result
            .lock()
            .expect("lock")
            .clone()
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "series",
                detail: "no add result seeded".to_owned(),
            })
    }

    async fn list(&self, filter: &SeriesFilter) -> Result<Vec<SeriesWithCounts>, ImportError> {
        let mut rows: Vec<Series> = self
            .series
            .lock()
            .expect("lock")
            .values()
            .filter(|series| {
                filter
                    .ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&series.id))
            })
            .cloned()
            .collect();
        rows.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
        let counts = self.list_counts.lock().expect("lock");
        Ok(rows
            .into_iter()
            .map(|series| {
                let (downloaded_episodes, total_episodes) =
                    counts.get(&series.id).copied().unwrap_or((0, 0));
                SeriesWithCounts {
                    series,
                    downloaded_episodes,
                    total_episodes,
                    season_count: 0,
                    next_airing: None,
                    announced_season: None,
                }
            })
            .collect())
    }

    async fn detail(&self, id: i64) -> Result<Option<SeriesDetail>, ImportError> {
        Ok(self.details.lock().expect("lock").get(&id).cloned())
    }

    async fn episodes(&self, series_id: i64) -> Result<Vec<EpisodeWithFile>, ImportError> {
        if !self.series.lock().expect("lock").contains_key(&series_id)
            && !self
                .episode_list
                .lock()
                .expect("lock")
                .contains_key(&series_id)
        {
            return Err(ImportError::SeriesNotFound { id: series_id });
        }
        Ok(self
            .episode_list
            .lock()
            .expect("lock")
            .get(&series_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn update(&self, id: i64, patch: &SeriesPatch) -> Result<Option<Series>, ImportError> {
        *self.last_update.lock().expect("lock") = Some((id, patch.clone()));
        let mut series = self.series.lock().expect("lock");
        Ok(series.get_mut(&id).map(|s| {
            if let Some(monitored) = patch.monitored {
                s.monitored = monitored;
            }
            if let Some(quality_profile_id) = patch.quality_profile_id {
                s.quality_profile_id = quality_profile_id;
            }
            if let Some(root_folder_id) = patch.root_folder_id {
                s.root_folder_id = root_folder_id;
            }
            s.clone()
        }))
    }

    async fn set_aliases(
        &self,
        id: i64,
        aliases: &[SeriesAlias],
    ) -> Result<AliasWrite, ImportError> {
        let refusal = self.alias_refusal.lock().expect("lock").clone();
        if let Some(refusal) = refusal {
            return Ok(AliasWrite::Refused(refusal));
        }
        let mut series = self.series.lock().expect("lock");
        Ok(series.get_mut(&id).map_or(AliasWrite::NoSeries, |stored| {
            let widened = aliases.iter().any(|alias| !stored.aliases.contains(alias));
            stored.aliases = aliases.to_vec();
            AliasWrite::Saved {
                series: Box::new(stored.clone()),
                widened,
            }
        }))
    }

    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        *self.last_delete.lock().expect("lock") = Some((id, delete_from_disk));
        if self.series.lock().expect("lock").remove(&id).is_some() {
            Ok(())
        } else {
            Err(ImportError::SeriesNotFound { id })
        }
    }

    async fn set_season_monitored(
        &self,
        series_id: i64,
        season_number: u16,
        monitored: bool,
    ) -> Result<Season, ImportError> {
        *self.last_season_toggle.lock().expect("lock") =
            Some((series_id, season_number, monitored));
        self.seasons
            .lock()
            .expect("lock")
            .get(&(series_id, season_number))
            .cloned()
            .map(|season| Season {
                monitored,
                ..season
            })
            .ok_or(ImportError::SeasonNotFound {
                series_id,
                number: season_number,
            })
    }

    async fn set_episode_monitored(
        &self,
        series_id: i64,
        episode_id: i64,
        monitored: bool,
    ) -> Result<Option<Episode>, ImportError> {
        *self.last_episode_toggle.lock().expect("lock") = Some((series_id, episode_id, monitored));
        Ok(self
            .episodes
            .lock()
            .expect("lock")
            .get(&(series_id, episode_id))
            .cloned()
            .map(|mut episode| {
                episode.monitored = monitored;
                episode
            }))
    }

    async fn search(
        &self,
        series_id: i64,
        scope: SearchScope,
    ) -> Result<ReleaseSearchView, ImportError> {
        *self.last_search_scope.lock().expect("lock") = Some(scope);
        if self.series.lock().expect("lock").contains_key(&series_id)
            || self.details.lock().expect("lock").contains_key(&series_id)
        {
            Ok(ReleaseSearchView {
                releases: self.releases.lock().expect("lock").clone(),
                failures: self.failures.lock().expect("lock").clone(),
                skipped: Vec::new(),
            })
        } else {
            Err(ImportError::SeriesNotFound { id: series_id })
        }
    }

    async fn grab(
        &self,
        series_id: i64,
        episode_id: Option<i64>,
        release: &GrabRelease,
        _now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        if *self.copy_downloading.lock().expect("lock") {
            return Err(ImportError::AlreadyDownloading);
        }
        let refusal = self.grab_refusal.lock().expect("lock").clone();
        let known = self.series.lock().expect("lock").contains_key(&series_id)
            || self.details.lock().expect("lock").contains_key(&series_id);
        match refusal {
            Some(detail) => Err(ImportError::NoCapableClient { detail }),
            None if known => {
                self.grabbed
                    .lock()
                    .expect("lock")
                    .push((series_id, episode_id, release.clone()));
                Ok(Some(format!("handle-{}", release.release_id)))
            }
            None => Ok(None),
        }
    }

    async fn history(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, ImportError> {
        if !self.series.lock().expect("lock").contains_key(&series_id)
            && !self.history.lock().expect("lock").contains_key(&series_id)
        {
            return Err(ImportError::SeriesNotFound { id: series_id });
        }
        Ok(self
            .history
            .lock()
            .expect("lock")
            .get(&series_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn calendar(
        &self,
        start: Timestamp,
        end: Timestamp,
        monitored_only: bool,
    ) -> Result<Vec<CalendarEntry>, ImportError> {
        *self.last_calendar.lock().expect("lock") = Some((start, end, monitored_only));
        Ok(self.calendar.lock().expect("lock").clone())
    }

    async fn refresh_series(&self, id: i64, _now: Timestamp) -> Result<SeriesRefresh, ImportError> {
        let series = self
            .series
            .lock()
            .expect("lock")
            .get(&id)
            .cloned()
            .ok_or(ImportError::SeriesNotFound { id })?;
        let (new_seasons, new_episodes) = *self.refresh_counts.lock().expect("lock");
        Ok(SeriesRefresh {
            series,
            new_seasons,
            new_episodes,
        })
    }

    async fn search_missing(
        &self,
        id: i64,
        _now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError> {
        self.step(format!("search {id}"));
        let gate = self.search_gate.lock().expect("lock").clone();
        if let Some(gate) = gate {
            gate.acquire().await.expect("gate").forget();
        }
        self.step(format!("done {id}"));
        if *self.search_failing.lock().expect("lock") {
            return Err(ImportError::SeriesNotFound { id });
        }
        if self.series.lock().expect("lock").contains_key(&id)
            || self.details.lock().expect("lock").contains_key(&id)
        {
            Ok(Some(crate::search_missing::SearchMissingSummary {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 2,
            }))
        } else {
            Ok(None)
        }
    }
}
