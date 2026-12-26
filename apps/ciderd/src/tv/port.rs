//! The composition root's [`SeriesLibrary`] implementation.
//!
//! The API may not name the metadata / download adapter crates, so the
//! TV-library orchestration the `/api/series` + `/api/calendar` REST surface
//! drives lives here in the composition root, behind the object-safe
//! [`SeriesLibrary`] port the API holds.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_api::series_routes::port::{
    AddSeries, CalendarEntry, SearchScope, SeasonMonitor, SeasonWithCounts, SeriesDetail,
    SeriesLibrary, SeriesPatch, SeriesRefresh, SeriesSource, SeriesWithCounts,
};
use cider_core::{
    Episode, EpisodeDetail, EpisodeHistory, EpisodeIndex, GrabTargetKind, LanguageCode, MediaType,
    QualityProfile, Season, SeasonNumbers, Series, SeriesAlias, SeriesCandidate,
    SeriesDetail as MetadataSeriesDetail, SeriesFull, SeriesStatus, TvdbId,
};
use cider_import::reference;
use cider_import::{ImportError, TitleLevel};
use cider_metadata::Freshness;
use cider_search::{
    AdapterCache, GrabRelease, IndexerFailures, ReleaseSearchView, ReleaseView, SearchService,
    SearchTarget, TargetedSearch,
};
use cider_storage::{
    AliasWrite, EpisodeWithFile, GrabTarget, GrabbedBy, NewEpisode, NewSeason,
    NewSeasonWithEpisodes, NewSeries, SeasonEpisodeCounts, SeriesEpisodeCounts, SeriesFilter,
    SeriesListFacets, SeriesMetadataPatch, SeriesUpdate, Storage,
};

use super::TvCollaborators;
use super::acquisition::{self, release_matches_scope, tv_search_queries};
use super::grab::{self, SeriesGrabs};
use crate::acquire;
use crate::acquire::query::AcquisitionQuery;
use crate::acquire::{StoredClients, VIDEO_TRANSPORTS};
use crate::search_budget::{BUDGET_GRACE, SEARCH_MONITORED_BUDGET, gather_until_deadline};

#[async_trait]
impl SeriesLibrary for TvCollaborators {
    async fn lookup(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, ImportError> {
        self.series()
            .search_series(query, year)
            .await
            .map_err(ImportError::from)
    }

    async fn add(&self, request: &AddSeries, now: Timestamp) -> Result<Series, ImportError> {
        let tvdb_id = self.resolve_tvdb(request.source).await?;
        reference::require_root_folder(self.storage(), request.root_folder_id, MediaType::Tv)
            .await?;
        reference::require_quality_profile(
            self.storage(),
            request.quality_profile_id,
            MediaType::Tv,
        )
        .await?;

        let full = self
            .series()
            .get_series_full(tvdb_id, Freshness::Cached)
            .await?;
        let new_series = new_series_from(&full.detail, tvdb_id, request, now);
        // Top-level monitored is derived from the seasons,
        // so the add-time intent maps onto the season-monitor policy: an explicit
        // `monitored: false` means monitor no season (children-all-unmonitored),
        // otherwise the requested `season_monitor` mode stands.
        let policy = if request.monitored {
            request.season_monitor
        } else {
            SeasonMonitor::None
        };
        let seasons = season_groups(&full, policy);
        // The series row + every season + every episode persist in one
        // transaction: a mid-flight failure (a provider-supplied duplicate
        // season/episode number, an FK violation, any DB error) rolls the whole
        // add back, so no orphan series row is left to block a retry on the
        // unique `tvdb_id` constraint.
        let repo = self.storage().series();
        match policy {
            SeasonMonitor::None => repo.create_with_children(&new_series, &seasons).await,
            SeasonMonitor::LatestOnly | SeasonMonitor::All => {
                repo.create_with_new_seasons(&new_series, &seasons).await
            }
        }
        .map_err(ImportError::from)
    }

    async fn list(&self, filter: &SeriesFilter) -> Result<Vec<SeriesWithCounts>, ImportError> {
        let series = self.storage().series().list(filter).await?;
        // Two aggregate passes over all listed series' episodes (each a single
        // GROUP BY series_id) rather than an N+1 per-series query — every row's
        // episodes with files, season count and next airing for the whole list.
        let series_ids: Vec<i64> = series.iter().map(|s| s.id).collect();
        let now = Timestamp::now();
        let counts = self
            .storage()
            .episodes()
            .counts_for_series(&series_ids)
            .await?;
        let facets = self
            .storage()
            .episodes()
            .list_facets_for_series(&series_ids, now.as_second())
            .await?;
        Ok(series
            .into_iter()
            .map(|series| {
                // A series with no episodes has no count / facet row; default it.
                let SeriesEpisodeCounts { downloaded, total } = counts
                    .get(&series.id)
                    .copied()
                    .unwrap_or(SeriesEpisodeCounts {
                        downloaded: 0,
                        total: 0,
                    });
                let SeriesListFacets {
                    season_count,
                    next_airing,
                    announced_season,
                } = facets.get(&series.id).copied().unwrap_or_default();
                SeriesWithCounts {
                    series,
                    downloaded_episodes: downloaded,
                    total_episodes: total,
                    season_count,
                    next_airing,
                    announced_season,
                }
            })
            .collect())
    }

    async fn detail(&self, id: i64) -> Result<Option<SeriesDetail>, ImportError> {
        let repo = self.storage().series();
        let new_seasons = repo.monitors_new_seasons(id).await?;
        let Some((series, monitors_new_seasons)) = repo.by_id(id).await?.zip(new_seasons) else {
            return Ok(None);
        };
        let seasons = self.storage().seasons().by_series(id).await?;
        let counts = self.storage().episodes().season_counts(id).await?;
        let recent_history = self.recent_history(id).await?;
        let seasons_with_counts = seasons
            .into_iter()
            .map(|season| {
                let counts = count_for(&counts, season.id);
                SeasonWithCounts::new(season, counts)
            })
            .collect();
        Ok(Some(SeriesDetail {
            series,
            monitors_new_seasons,
            seasons: seasons_with_counts,
            recent_history,
        }))
    }

    async fn episodes(&self, series_id: i64) -> Result<Vec<EpisodeWithFile>, ImportError> {
        self.require_series(series_id).await?;
        // One indexed pass (`EXISTS` on the file-join) rather than an N+1
        // `episode_files().for_episode(..)` per row — the storage helper carries
        // the `has_file` signal so the UI's per-episode list is a single query.
        self.storage()
            .episodes()
            .by_series_with_file_presence(series_id)
            .await
            .map_err(ImportError::from)
    }

    async fn update(&self, id: i64, patch: &SeriesPatch) -> Result<Option<Series>, ImportError> {
        if let Some(root_folder_id) = patch.root_folder_id {
            reference::require_root_folder(self.storage(), root_folder_id, MediaType::Tv).await?;
        }
        if let Some(quality_profile_id) = patch.quality_profile_id {
            reference::require_quality_profile(self.storage(), quality_profile_id, MediaType::Tv)
                .await?;
        }
        // Read with the switch still off, so that a season that came out unseen
        // meanwhile arrives unmonitored, and one listed since tells that it has
        // started.
        if patch.new_seasons == Some(true)
            && self.storage().series().monitors_new_seasons(id).await? == Some(false)
        {
            self.refresh_series(id, Timestamp::now()).await?;
        }
        // A `monitored` PATCH is a BULK fan-out: top-level
        // monitored is derived, so setting it sets every season + episode of the
        // series in one transaction. Absent series → 404 (Ok(None)).
        if let Some(monitored) = patch.monitored
            && self
                .storage()
                .series()
                .set_series_monitored(id, monitored)
                .await?
                .is_none()
        {
            return Ok(None);
        }
        if let Some(new_seasons) = patch.new_seasons {
            self.storage()
                .series()
                .set_new_seasons_monitored(id, new_seasons, Timestamp::now())
                .await?;
        }
        // Placement columns (quality profile / root folder) go through the plain
        // PATCH, which returns the row with its now-derived monitored value. An
        // all-`None` placement PATCH is a harmless no-op that still returns the
        // (possibly monitor-fanned-out) row.
        let update = SeriesUpdate {
            status: None,
            quality_profile_id: patch.quality_profile_id,
            root_folder_id: patch.root_folder_id,
            path: None,
        };
        self.storage()
            .series()
            .update(id, &update)
            .await
            .map_err(ImportError::from)
    }

    async fn set_aliases(
        &self,
        id: i64,
        aliases: &[SeriesAlias],
    ) -> Result<AliasWrite, ImportError> {
        self.storage()
            .series()
            .set_aliases(id, aliases)
            .await
            .map_err(ImportError::from)
    }

    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        self.require_series(id).await?;
        if delete_from_disk {
            self.remove_series_files_from_disk(id).await?;
        }
        let left = self.storage().series().delete(id).await?;
        cider_search::remove_left_downloads(self.storage(), self.adapter_cache(), left);
        Ok(())
    }

    async fn set_season_monitored(
        &self,
        series_id: i64,
        season_number: u16,
        monitored: bool,
    ) -> Result<Season, ImportError> {
        let season = self
            .storage()
            .seasons()
            .by_series_and_number(series_id, season_number)
            .await?
            .ok_or(ImportError::SeasonNotFound {
                series_id,
                number: season_number,
            })?;
        self.storage()
            .seasons()
            .set_monitored_with_episodes(season.id, monitored)
            .await?;
        Ok(Season {
            monitored,
            ..season
        })
    }

    async fn set_episode_monitored(
        &self,
        series_id: i64,
        episode_id: i64,
        monitored: bool,
    ) -> Result<Option<Episode>, ImportError> {
        let Some(episode) = self.storage().episodes().by_id(episode_id).await? else {
            return Ok(None);
        };
        // Guard the episode belongs to the addressed series so a wrong-series
        // path is a clean not-found, not a cross-series toggle.
        if episode.series_id != series_id {
            return Ok(None);
        }
        self.storage()
            .episodes()
            .set_monitored(episode_id, monitored)
            .await?;
        Ok(Some(Episode {
            monitored,
            ..episode
        }))
    }

    async fn search(
        &self,
        series_id: i64,
        scope: SearchScope,
    ) -> Result<ReleaseSearchView, ImportError> {
        let Some(series) = self.storage().series().by_id(series_id).await? else {
            return Err(ImportError::SeriesNotFound { id: series_id });
        };
        let profile = reference::quality_profile(self.storage(), series.quality_profile_id).await?;
        let numbers = self.storage().seasons().numbers(series_id).await?;
        let episodes = self.storage().episodes().by_series(series_id).await?;
        let in_scope = scoped_episodes(&numbers, &episodes, scope);
        if is_empty_scope(scope, in_scope.len()) {
            // Distinct from "found no releases": there was nothing to search for
            // because the scope resolves to no episodes. Surface it so the result
            // does not silently read as an empty no-releases list.
            tracing::warn!(
                series_id,
                ?scope,
                "tv search: no episodes in scope; nothing to search",
            );
            return Ok(ReleaseSearchView::default());
        }

        let scoped: Vec<(u16, u16)> = in_scope
            .iter()
            .map(|scoped| (scoped.season, scoped.episode.number))
            .collect();
        // The scoped episodes' own titles join the series title as the promo
        // cliff's exemption set: a picker result named
        // `Show.S01E03.The.Trailer.Park.1080p.WEB` is the episode, not a trailer.
        let scoped_titles: Vec<String> = in_scope
            .iter()
            .filter_map(|scoped| scoped.episode.title.clone())
            .collect();
        let index = EpisodeIndex::of_series(&numbers, &episodes);

        let picker = TvPicker {
            storage: self.storage(),
            adapter_cache: self.adapter_cache(),
            series,
            scope,
            scoped,
            scoped_titles,
            index,
            profile,
        };
        Ok(picker.ranked_releases().await)
    }

    async fn grab(
        &self,
        series_id: i64,
        episode_id: Option<i64>,
        release: &GrabRelease,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        let Some(series) = self.storage().series().by_id(series_id).await? else {
            return Ok(None);
        };
        self.require_episode_of(series_id, episode_id).await?;
        let title = GrabTarget {
            kind: GrabTargetKind::Series,
            id: series_id,
        };
        acquire::shared::refuse_a_copy_downloading(self.storage(), &release.release_id, title)
            .await?;
        // Coverage is derived from the release title since the manual request
        // carries no scope, and it names the files the grab downloads.
        let coverage = grab::release_coverage(self.storage(), series_id, &release.title).await?;
        let clients = StoredClients::new(self.storage().clone(), self.adapter_cache().clone());
        let grab = self
            .grabs_over(Arc::new(clients))
            .grab(
                &series,
                release,
                GrabbedBy::Operator { episode_id },
                now,
                coverage,
            )
            .await?;
        Ok(Some(grab.external_id.unwrap_or(grab.release_id)))
    }

    async fn history(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, ImportError> {
        self.require_series(series_id).await?;
        self.storage()
            .episode_history()
            .by_series(series_id)
            .await
            .map_err(ImportError::from)
    }

    async fn calendar(
        &self,
        start: Timestamp,
        end: Timestamp,
        monitored_only: bool,
    ) -> Result<Vec<CalendarEntry>, ImportError> {
        let rows = self
            .storage()
            .episodes()
            .for_calendar(start, end, monitored_only)
            .await?;
        let mut series_cache: std::collections::HashMap<i64, Series> =
            std::collections::HashMap::new();
        let mut entries: Vec<CalendarEntry> = Vec::with_capacity(rows.len());
        for row in rows {
            let series_id = row.episode.series_id;
            let series = if let Some(series) = series_cache.get(&series_id) {
                series.clone()
            } else {
                let Some(series) = self.storage().series().by_id(series_id).await? else {
                    // An episode whose series vanished is a storage anomaly, not
                    // a calendar row — skip it rather than fabricate one.
                    continue;
                };
                series_cache.insert(series_id, series.clone());
                series
            };
            entries.push(CalendarEntry {
                episode: row.episode,
                series,
                season_number: row.season_number,
                has_file: row.has_file,
                size_bytes: row.size_bytes,
                season_episode_count: row.season_episode_count,
                last_search_at: row.last_search_at,
            });
        }
        Ok(entries)
    }

    async fn refresh_series(&self, id: i64, now: Timestamp) -> Result<SeriesRefresh, ImportError> {
        // A manual Refresh never answers from the provider's cache.
        self.refresh_series_from(id, now, Freshness::Fresh).await
    }

    async fn search_missing(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<Option<cider_api::SearchMissingSummary>, ImportError> {
        let Some(series) = self.storage().series().by_id(id).await? else {
            return Ok(None);
        };
        let clients = Arc::new(StoredClients::new(
            self.storage().clone(),
            self.adapter_cache().clone(),
        ));
        acquire::shared::egress_gate(&clients, &VIDEO_TRANSPORTS).await?;
        Ok(Some(
            super::rss::search_series_missing_now(self.grabs_over(clients), &series, now).await,
        ))
    }
}

impl TvCollaborators {
    fn grabs_over(&self, clients: Arc<StoredClients>) -> SeriesGrabs {
        SeriesGrabs::new(
            self.storage().clone(),
            self.adapter_cache().clone(),
            self.events().clone(),
            clients,
        )
    }

    pub(crate) async fn refresh_series_from(
        &self,
        id: i64,
        now: Timestamp,
        freshness: Freshness,
    ) -> Result<SeriesRefresh, ImportError> {
        let series = self
            .storage()
            .series()
            .by_id(id)
            .await?
            .ok_or(ImportError::SeriesNotFound { id })?;
        let full = self
            .series()
            .get_series_full(series.tvdb_id, freshness)
            .await?;
        let patch = SeriesMetadataPatch::from(&full.detail);
        // The refresh ignores the `monitored` placeholders, so none is set.
        let children = season_groups(&full, SeasonMonitor::None);
        let refreshed = self
            .storage()
            .series()
            .refresh(id, &patch, &children, now)
            .await?
            .ok_or(ImportError::SeriesNotFound { id })?;
        Ok(SeriesRefresh {
            series: refreshed.series,
            new_seasons: refreshed.new_seasons,
            new_episodes: refreshed.new_episodes,
        })
    }

    async fn require_series(&self, id: i64) -> Result<(), ImportError> {
        self.storage()
            .series()
            .by_id(id)
            .await?
            .map(|_series| ())
            .ok_or(ImportError::SeriesNotFound { id })
    }

    async fn require_episode_of(
        &self,
        series_id: i64,
        episode_id: Option<i64>,
    ) -> Result<(), ImportError> {
        let Some(id) = episode_id else {
            return Ok(());
        };
        self.storage()
            .episodes()
            .by_id(id)
            .await?
            .filter(|episode| episode.series_id == series_id)
            .map(|_episode| ())
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "episode",
                detail: format!("series {series_id} has no episode {id}"),
            })
    }

    async fn resolve_tvdb(&self, source: SeriesSource) -> Result<TvdbId, ImportError> {
        match source {
            SeriesSource::Tvdb(tvdb_id) => Ok(tvdb_id),
            SeriesSource::Tmdb(tmdb_id) => self
                .series()
                .resolve_tvdb_from_tmdb(tmdb_id)
                .await?
                .ok_or_else(|| ImportError::MetadataNotFound {
                    query: format!("tmdb_id {tmdb_id} has no tvdb cross-reference"),
                }),
        }
    }

    async fn remove_series_files_from_disk(&self, series_id: i64) -> Result<(), ImportError> {
        let roots = self
            .storage()
            .root_folders()
            .paths_for(MediaType::Tv)
            .await?;
        let paths: Vec<PathBuf> = self
            .storage()
            .series()
            .owned_file_paths(series_id)
            .await?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        tracing::info!(
            series_id,
            files = paths.len(),
            "deleting series episode files from disk"
        );
        cider_import::delete_from_library(TitleLevel::Series, roots, paths)
            .await
            .map_err(ImportError::from)
    }

    async fn recent_history(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, ImportError> {
        let mut rows = self
            .storage()
            .episode_history()
            .by_series(series_id)
            .await?;
        rows.truncate(RECENT_HISTORY_LIMIT);
        Ok(rows)
    }
}

const RECENT_HISTORY_LIMIT: usize = 20;

// The library folder path is laid down at import time, so it starts `None`.
fn new_series_from(
    detail: &MetadataSeriesDetail,
    tvdb_id: TvdbId,
    request: &AddSeries,
    now: Timestamp,
) -> NewSeries {
    NewSeries {
        tvdb_id,
        tmdb_id: detail.tmdb_id,
        imdb_id: detail.imdb_id.clone(),
        title: detail.title.clone(),
        original_title: detail.original_title.clone(),
        original_language: detail
            .original_language
            .as_deref()
            .and_then(LanguageCode::parse),
        year: detail.year,
        status: detail.status,
        overview: detail.overview.clone(),
        network: detail.network.clone(),
        poster_url: detail.poster_url.clone(),
        backdrop_url: detail.backdrop_url.clone(),
        quality_profile_id: request.quality_profile_id,
        root_folder_id: request.root_folder_id,
        path: None,
        added_at: now,
    }
}

// The surrogate `series_id` / `season_id` foreign keys are not known until the inserts run, so they are left as `0` placeholders the storage method overwrites with the ids it assigns.
fn season_groups(full: &SeriesFull, policy: SeasonMonitor) -> Vec<NewSeasonWithEpisodes> {
    let monitored_seasons = monitored_season_numbers(full, policy);
    let mut seen = HashSet::new();
    let listed: Vec<&EpisodeDetail> = full
        .episodes
        .iter()
        .filter(|episode| seen.insert((episode.season_number, episode.episode_number)))
        .collect();

    full.season_numbers()
        .into_iter()
        .map(|number| {
            let monitored = monitored_seasons.contains(&number);
            let episodes = listed
                .iter()
                .filter(|episode| episode.season_number == number)
                .map(|episode| new_episode_from(episode, monitored))
                .collect();
            NewSeasonWithEpisodes {
                season: NewSeason {
                    series_id: 0,
                    number,
                    monitored,
                },
                episodes,
            }
        })
        .collect()
}

// The `series_id` / `season_id` foreign keys are `0` placeholders the atomic insert overwrites with the surrogate ids it assigns.
fn new_episode_from(episode: &EpisodeDetail, season_monitored: bool) -> NewEpisode {
    NewEpisode {
        series_id: 0,
        season_id: 0,
        number: episode.episode_number,
        absolute_number: episode.absolute_number,
        title: episode.title.clone(),
        aired_at: episode.aired_at,
        monitored: season_monitored,
    }
}

// Season `0` (specials) is eligible only when it genuinely holds the latest air date.
fn monitored_season_numbers(full: &SeriesFull, policy: SeasonMonitor) -> BTreeSet<u16> {
    match policy {
        SeasonMonitor::All => full.season_numbers(),
        SeasonMonitor::None => BTreeSet::new(),
        SeasonMonitor::LatestOnly => latest_season(full).into_iter().collect(),
    }
}

// When no episode carries an air date, the highest season number is the fallback so a brand-new series still monitors something.
fn latest_season(full: &SeriesFull) -> Option<u16> {
    let continuing = full.detail.status == SeriesStatus::Continuing;
    let dated = full
        .episodes
        .iter()
        .filter_map(|episode| episode.aired_at.map(|aired| (aired, episode.season_number)));
    let latest = if continuing {
        // Continuing: the season owning the single latest air date (future
        // episodes count — that is the currently-airing season).
        dated
            .max_by_key(|(aired, _)| *aired)
            .map(|(_, season)| season)
    } else {
        // Ended / upcoming: the last season with an *already aired* episode.
        let now = Timestamp::now();
        full.episodes
            .iter()
            .filter(|episode| episode.aired_at.is_some_and(|aired| aired <= now))
            .map(|episode| episode.season_number)
            .max()
    };
    latest.or_else(|| {
        full.episodes
            .iter()
            .map(|episode| episode.season_number)
            .max()
    })
}

fn count_for(counts: &[SeasonEpisodeCounts], season_id: i64) -> Option<SeasonEpisodeCounts> {
    counts.iter().copied().find(|c| c.season_id == season_id)
}

// A manual search ignores the monitored flag (which governs only the automatic loops).
fn scoped_episodes<'episode>(
    numbers: &SeasonNumbers,
    episodes: &'episode [Episode],
    scope: SearchScope,
) -> Vec<ScopedEpisode<'episode>> {
    episodes
        .iter()
        .filter_map(|episode| {
            numbers
                .number_of(episode.season_id)
                .map(|season| ScopedEpisode { season, episode })
        })
        .filter(|scoped| match scope {
            SearchScope::Series => true,
            SearchScope::Season(number) => scoped.season == number,
            SearchScope::Episode(episode_id) => scoped.episode.id == episode_id,
        })
        .collect()
}

// An `Episode` scope targets one explicit episode, so it is never this case.
fn is_empty_scope(scope: SearchScope, scoped_count: usize) -> bool {
    scoped_count == 0 && !matches!(scope, SearchScope::Episode(_))
}

struct ScopedEpisode<'episode> {
    season: u16,
    episode: &'episode Episode,
}

struct TvPicker<'a> {
    storage: &'a Storage,
    adapter_cache: &'a AdapterCache,
    series: Series,
    scope: SearchScope,
    scoped: Vec<(u16, u16)>,
    scoped_titles: Vec<String>,
    index: EpisodeIndex,
    profile: QualityProfile,
}

impl TvPicker<'_> {
    // Shared across the scope's queries because they all search for the same entity.
    fn picker_target(&self) -> SearchTarget {
        acquisition::series_target(&self.series, self.scoped_titles.iter().cloned())
    }

    fn queries(&self) -> Vec<AcquisitionQuery> {
        tv_search_queries(&self.series.title, self.scope, &self.scoped)
    }

    // The queries return every show carrying the searched words, and the
    // bare-title query every season, so a result must be a release of the
    // series naming the searched scope.
    fn in_scope(&self, title: &str) -> bool {
        acquisition::release_is_the_series(self.series.titled(), title)
            && release_matches_scope(title, &self.index, self.scope, &self.scoped)
    }

    // The queries run concurrently under `budget`, below the router's 30s, so
    // a large series returns partial ranked results instead of the time limit's
    // 503. Every indexer is cut at the budget and the gather waits a
    // grace past it, so an indexer still running then is reported as timed
    // out, never dropped with its query. `&[]` searches every indexer.
    async fn search(&self, queries: &[AcquisitionQuery], budget: Duration) -> Found {
        let service =
            SearchService::new(self.storage, self.adapter_cache.clone()).with_budget(Some(budget));
        let runs = queries.iter().map(|query| {
            let service = &service;
            let profile = self.profile.clone();
            async move {
                service
                    .search_targeted_diagnosed(
                        &query.text,
                        &query.categories,
                        &[],
                        profile,
                        query.tv.clone().map_or_else(
                            || self.picker_target(),
                            |tv| self.picker_target().with_tv(tv),
                        ),
                    )
                    .await
                    .unwrap_or_else(|err| {
                        // Best-effort partial results: a failed query
                        // contributes nothing but must stay diagnosable.
                        tracing::warn!(query = %query.text, error = %err, "tv picker query failed; continuing with partial results");
                        TargetedSearch::default()
                    })
            }
        });
        let (per_query, timed_out) =
            gather_until_deadline(runs, budget.saturating_add(BUDGET_GRACE)).await;
        if timed_out {
            tracing::warn!(
                series_id = self.series.id,
                scope = ?self.scope,
                "tv search hit its aggregate budget; returning partial ranked results",
            );
        }
        let (kept, failures): (Vec<_>, Vec<_>) = per_query
            .into_iter()
            .map(|found| (found.kept, found.failures))
            .unzip();
        Found {
            releases: kept.into_iter().flatten().collect(),
            failures: failures
                .into_iter()
                .fold(IndexerFailures::default(), IndexerFailures::merge),
        }
    }

    // It grabs nothing and never reads whether anything is wanted, so the
    // picker cannot be gated on it.
    async fn ranked_releases(&self) -> ReleaseSearchView {
        let Found { releases, failures } =
            self.search(&self.queries(), SEARCH_MONITORED_BUDGET).await;
        let candidates = releases.len();
        let mut ranked: Vec<ReleaseView> = releases
            .into_iter()
            .filter(|release| self.in_scope(&release.title))
            .collect();
        // An empty picker must say when the scope filter refused every release,
        // or a filter that is too strict reads exactly like trackers that
        // published nothing.
        if 0 < candidates && ranked.is_empty() {
            tracing::info!(
                loop_kind = "tv",
                library_target = %format!("series #{} ({:?})", self.series.id, self.scope),
                candidates,
                "ranked search rejected every candidate as not the wanted release",
            );
        }
        cider_search::rank_releases(&mut ranked);
        ReleaseSearchView::new(ranked, failures)
    }
}

struct Found {
    releases: Vec<ReleaseView>,
    failures: IndexerFailures,
}

#[cfg(test)]
mod test;
