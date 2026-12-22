//! The composition root's [`SeriesLibrary`] implementation.
//!
//! The API may not name the metadata / download adapter crates, so the
//! TV-library orchestration the `/api/series` + `/api/calendar` REST surface
//! drives lives here in the composition root, behind the object-safe
//! [`SeriesLibrary`] port the API holds.

use std::collections::HashSet;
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
use cider_metadata::{Freshness, SeriesMetadataProviderExt as _};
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
        self.storage()
            .series()
            .delete(id)
            .await
            .map_err(ImportError::from)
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
        let coverage =
            super::rss::release_coverage(self.storage(), series_id, &release.title).await?;
        let router = StoredClients::new(self.storage().clone(), self.adapter_cache().clone());
        let grab = super::rss::grab_series_release(
            self.storage(),
            self.events(),
            self.adapter_cache(),
            &router,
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
            crate::tv::rss::search_series_missing_now(
                self.storage(),
                self.adapter_cache(),
                self.events(),
                clients,
                &series,
                now,
            )
            .await,
        ))
    }
}

impl TvCollaborators {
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
    let mut season_numbers: Vec<u16> = full
        .episodes
        .iter()
        .map(|episode| episode.season_number)
        .collect();
    season_numbers.sort_unstable();
    season_numbers.dedup();
    let mut seen = HashSet::new();
    let listed: Vec<&EpisodeDetail> = full
        .episodes
        .iter()
        .filter(|episode| seen.insert((episode.season_number, episode.episode_number)))
        .collect();

    season_numbers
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
fn monitored_season_numbers(
    full: &SeriesFull,
    policy: SeasonMonitor,
) -> std::collections::HashSet<u16> {
    let all_seasons: std::collections::HashSet<u16> = full
        .episodes
        .iter()
        .map(|episode| episode.season_number)
        .collect();
    match policy {
        SeasonMonitor::All => all_seasons,
        SeasonMonitor::None => std::collections::HashSet::new(),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;

    fn tv_profile() -> cider_core::QualityProfile {
        cider_core::QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "tv",
                cider_core::MediaType::Tv,
                &[cider_core::QualityTier::WebDl1080p],
                cider_core::QualityTier::WebDl1080p,
            )
        }
    }

    use super::{TvPicker, latest_season, monitored_season_numbers};
    use crate::acquire::test_support::dialling_cache;
    use cider_api::series_routes::port::SeasonMonitor;
    use cider_core::{EpisodeDetail, SeriesDetail, SeriesFull, SeriesStatus};
    use cider_storage::test_util::{self, TestStorage, at, storage};

    #[tokio::test]
    async fn the_picker_exempts_every_scoped_episode_title() {
        // The picker searches one scope with several queries, so its exemption
        // set is the scope's: the series plus every episode in it.
        let TestStorage { storage, dir: _dir } = storage().await;
        let cache = dialling_cache();
        let picker = TvPicker {
            storage: &storage,
            adapter_cache: &cache,
            series: cider_core::Series {
                id: 1,
                tvdb_id: cider_core::TvdbId::try_from(1_i64).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Show".to_owned(),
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
            },
            scope: cider_api::series_routes::port::SearchScope::Season(1),
            scoped: vec![(1, 1), (1, 3)],
            scoped_titles: vec!["Pilot".to_owned(), "The Trailer Park".to_owned()],
            index: std::iter::empty::<(u16, &cider_core::Episode)>().collect(),
            profile: cider_core::QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "HD",
                    cider_core::MediaType::Tv,
                    &[],
                    cider_core::QualityTier::WebDl1080p,
                )
            },
        };
        assert_eq!(
            &cider_core::TargetTitles::new(["Show", "Pilot", "The Trailer Park"]),
            picker.picker_target().titles(),
        );
        storage.close().await;
    }

    fn episode(season: u16, number: u16, aired: Option<i64>) -> EpisodeDetail {
        EpisodeDetail {
            season_number: season,
            episode_number: number,
            absolute_number: None,
            title: None,
            aired_at: aired.map(at),
            overview: None,
        }
    }

    fn full(status: SeriesStatus, episodes: Vec<EpisodeDetail>) -> SeriesFull {
        SeriesFull {
            detail: SeriesDetail {
                title: "Test".to_owned(),
                original_title: None,
                year: None,
                status,
                overview: None,
                imdb_id: None,
                tmdb_id: None,
                tvdb_id: None,
                genres: Vec::new(),
                network: None,
                poster_url: None,
                backdrop_url: None,
                original_language: None,
                trailer_key: None,
                cast: Vec::new(),
                certification: None,
            },
            episodes,
        }
    }

    #[test]
    fn all_monitors_every_season() {
        let f = full(
            SeriesStatus::Ended,
            vec![
                episode(1, 1, Some(10)),
                episode(2, 1, Some(20)),
                episode(3, 1, None),
            ],
        );
        let seasons = monitored_season_numbers(&f, SeasonMonitor::All);
        assert_eq!(3, seasons.len());
        assert!(seasons.contains(&1) && seasons.contains(&2) && seasons.contains(&3));
    }

    #[test]
    fn none_monitors_no_season() {
        let f = full(SeriesStatus::Continuing, vec![episode(1, 1, Some(10))]);
        assert!(monitored_season_numbers(&f, SeasonMonitor::None).is_empty());
    }

    #[test]
    fn latest_only_continuing_picks_season_with_latest_air_date_including_future() {
        // Season 3 has the latest (future-dated) episode → it is "latest" for a
        // continuing series even though season 2's finale already aired.
        let now = Timestamp::now().as_second();
        let f = full(
            SeriesStatus::Continuing,
            vec![
                episode(1, 1, Some(now - 3_000)),
                episode(2, 1, Some(now - 1_000)),
                episode(3, 1, Some(now + 10_000)),
            ],
        );
        assert_eq!(Some(3), latest_season(&f));
        let seasons = monitored_season_numbers(&f, SeasonMonitor::LatestOnly);
        assert_eq!(1, seasons.len());
        assert!(seasons.contains(&3));
    }

    #[test]
    fn latest_only_ended_picks_last_aired_season_not_future() {
        // An ended series with a stray future-dated special: the last *aired*
        // season (2) wins, not the future special's season (5).
        let now = Timestamp::now().as_second();
        let f = full(
            SeriesStatus::Ended,
            vec![
                episode(1, 1, Some(now - 5_000)),
                episode(2, 1, Some(now - 1_000)),
                episode(5, 1, Some(now + 50_000)),
            ],
        );
        assert_eq!(Some(2), latest_season(&f));
    }

    #[test]
    fn latest_only_falls_back_to_highest_season_when_no_air_dates() {
        let f = full(
            SeriesStatus::Upcoming,
            vec![episode(1, 1, None), episode(2, 1, None)],
        );
        assert_eq!(Some(2), latest_season(&f));
        let seasons = monitored_season_numbers(&f, SeasonMonitor::LatestOnly);
        assert!(seasons.contains(&2) && !seasons.contains(&1));
    }

    #[test]
    fn latest_only_empty_metadata_monitors_nothing() {
        let f = full(SeriesStatus::Continuing, Vec::new());
        assert_eq!(None, latest_season(&f));
        assert!(monitored_season_numbers(&f, SeasonMonitor::LatestOnly).is_empty());
    }

    mod search_queries {
        use super::super::{SearchScope, is_empty_scope};

        #[test]
        fn empty_scope_signal_fires_for_empty_series_and_season_scopes() {
            assert!(is_empty_scope(SearchScope::Series, 0));
            assert!(is_empty_scope(SearchScope::Season(1), 0));
        }

        #[test]
        fn empty_scope_signal_is_silent_when_episodes_exist() {
            assert!(!is_empty_scope(SearchScope::Series, 3));
            assert!(!is_empty_scope(SearchScope::Season(1), 2));
        }

        #[test]
        fn empty_scope_signal_does_not_fire_for_episode_scope() {
            // An episode scope targets one explicit episode, so an empty scoped
            // set there is a real not-found, not the empty-scope case the signal
            // is for.
            assert!(!is_empty_scope(SearchScope::Episode(7), 0));
        }
    }

    mod add_by_tmdb {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

        use super::{dialling_cache, tv_profile};

        use std::sync::Arc;

        use jiff::Timestamp;
        use tempfile::TempDir;

        use cider_api::series_routes::port::{
            AddSeries, SeasonMonitor, SeriesLibrary, SeriesSource,
        };
        use cider_core::{
            EpisodeDetail, LanguageCode, MediaType, SeriesDetail, SeriesStatus, TmdbId, TvdbId,
        };
        use cider_events::{BusConfig, EventBus};
        use cider_import::ImportError;
        use cider_storage::test_util::{TestStorage, storage};
        use cider_storage::{NewQualityProfile, NewRootFolder};
        use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;

        use crate::tv::TvCollaborators;

        const TMDB_ID: u32 = 1396;
        const RESOLVED_TVDB: u32 = 81_189;

        fn add_fake(resolves: bool, pilot_listings: usize) -> FakeSeriesMetadataProvider {
            let tvdb = TvdbId::try_from(RESOLVED_TVDB).expect("tvdb");
            let pilot = EpisodeDetail {
                season_number: 1,
                episode_number: 1,
                absolute_number: Some(1),
                title: Some("Pilot".to_owned()),
                aired_at: Some(Timestamp::now()),
                overview: None,
            };
            let fake = FakeSeriesMetadataProvider::new()
                .with_series(
                    tvdb,
                    SeriesDetail {
                        title: "Breaking Bad".to_owned(),
                        original_title: None,
                        year: Some(2008),
                        status: SeriesStatus::Ended,
                        overview: None,
                        imdb_id: None,
                        tmdb_id: TmdbId::try_from(TMDB_ID).ok(),
                        tvdb_id: Some(tvdb),
                        genres: Vec::new(),
                        network: None,
                        poster_url: url::Url::parse("https://image.example/poster.jpg").ok(),
                        backdrop_url: url::Url::parse("https://image.example/backdrop.jpg").ok(),
                        original_language: Some("ko".to_owned()),
                        trailer_key: None,
                        cast: Vec::new(),
                        certification: None,
                    },
                )
                .with_episodes(tvdb, std::iter::repeat_n(pilot, pilot_listings).collect());
            if resolves {
                fake.with_tvdb_id(TmdbId::try_from(TMDB_ID).expect("tmdb"), tvdb)
            } else {
                fake
            }
        }

        async fn collaborators(resolves: bool) -> (TvCollaborators, i64, i64, TempDir) {
            let seeded = collaborators_over(add_fake(resolves, 1)).await;
            (
                seeded.collaborators,
                seeded.root_id,
                seeded.profile_id,
                seeded.dir,
            )
        }

        struct SeededCollaborators {
            collaborators: TvCollaborators,
            root_id: i64,
            profile_id: i64,
            dir: TempDir,
        }

        async fn collaborators_over(stub: FakeSeriesMetadataProvider) -> SeededCollaborators {
            let TestStorage { storage, dir } = storage().await;
            let now = Timestamp::now();
            let root = storage
                .root_folders()
                .create(&NewRootFolder {
                    path: "/tv".to_owned(),
                    media_type: MediaType::Tv,
                    created_at: now,
                })
                .await
                .expect("root");
            let profile = storage
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile: tv_profile(),
                    created_at: now,
                })
                .await
                .expect("profile");
            let (event_bus, _dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            let service = Arc::new(stub);
            let collaborators = TvCollaborators::from_parts(
                storage,
                service,
                Arc::new(event_bus),
                dialling_cache(),
            );
            SeededCollaborators {
                collaborators,
                root_id: root.id,
                profile_id: profile.id,
                dir,
            }
        }

        fn add_request(tmdb: u32, root_folder_id: i64, quality_profile_id: i64) -> AddSeries {
            AddSeries {
                source: SeriesSource::Tmdb(TmdbId::try_from(tmdb).expect("tmdb")),
                root_folder_id,
                quality_profile_id,
                monitored: true,
                season_monitor: SeasonMonitor::All,
            }
        }

        #[tokio::test]
        async fn add_by_tmdb_id_resolves_tvdb_and_persists_the_series() {
            let (collaborators, root_id, profile_id, _dir) = collaborators(true).await;
            let series = collaborators
                .add(&add_request(TMDB_ID, root_id, profile_id), Timestamp::now())
                .await
                .expect("add by tmdb resolves and persists");
            // The persisted series carries the TVDB id the TMDB cross-ref mapped
            // to — the add went through the TVDB-keyed metadata fetch.
            assert_eq!(RESOLVED_TVDB, series.tvdb_id.get());
            let stored = collaborators
                .storage()
                .series()
                .by_id(series.id)
                .await
                .expect("by_id")
                .expect("series persisted");
            assert_eq!(RESOLVED_TVDB, stored.tvdb_id.get());
            assert_eq!(
                url::Url::parse("https://image.example/poster.jpg").ok(),
                stored.poster_url,
            );
            assert_eq!(
                url::Url::parse("https://image.example/backdrop.jpg").ok(),
                stored.backdrop_url,
            );
            let episodes = collaborators
                .storage()
                .episodes()
                .by_series(series.id)
                .await
                .expect("episodes");
            assert_eq!(1, episodes.len(), "the metadata episode was persisted");
            collaborators.storage().close().await;
        }

        // A provider listing one episode twice adds the series with that episode
        // once instead of refusing the add.
        #[tokio::test]
        async fn add_keeps_one_of_an_episode_the_provider_lists_twice() {
            let seeded = collaborators_over(add_fake(true, 2)).await;

            let series = seeded
                .collaborators
                .add(
                    &add_request(TMDB_ID, seeded.root_id, seeded.profile_id),
                    Timestamp::now(),
                )
                .await
                .expect("a duplicate provider episode must not refuse the add");

            assert_eq!(
                1,
                seeded
                    .collaborators
                    .storage()
                    .episodes()
                    .by_series(series.id)
                    .await
                    .expect("episodes")
                    .len(),
                "the episode the provider lists twice lands once",
            );
            seeded.collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn add_stores_the_series_original_language() {
            let (collaborators, root_id, profile_id, _dir) = collaborators(true).await;

            let series = collaborators
                .add(&add_request(TMDB_ID, root_id, profile_id), Timestamp::now())
                .await
                .expect("add by tmdb resolves and persists");
            let stored = collaborators
                .storage()
                .series()
                .by_id(series.id)
                .await
                .expect("by_id")
                .expect("series persisted");

            assert_eq!(
                (LanguageCode::parse("ko"), LanguageCode::parse("ko")),
                (series.original_language, stored.original_language),
                "the add stores the provider detail's original language",
            );
            collaborators.storage().close().await;
        }

        // Acceptance: an explicit `monitored: false`
        // on add maps to children-all-unmonitored — it forces `SeasonMonitor::None`
        // over the requested `All`, so no season is monitored and the series reads
        // derived-unmonitored (top-level monitored is derived).
        #[tokio::test]
        async fn add_with_monitored_false_yields_a_derived_unmonitored_series() {
            let (collaborators, root_id, profile_id, _dir) = collaborators(true).await;
            let mut request = add_request(TMDB_ID, root_id, profile_id);
            request.monitored = false;
            let series = collaborators
                .add(&request, Timestamp::now())
                .await
                .expect("add");

            assert!(
                !series.monitored,
                "monitored:false on add yields a derived-unmonitored series",
            );
            let seasons = collaborators
                .storage()
                .seasons()
                .by_series(series.id)
                .await
                .expect("seasons");
            assert!(!seasons.is_empty(), "the season row(s) still persisted");
            assert!(
                seasons.iter().all(|s| !s.monitored),
                "the monitored:false fold left every season unmonitored",
            );
            collaborators.storage().close().await;
        }

        // Season 1 has aired and season 2 is listed with no date, as an announced
        // one is.
        #[tokio::test]
        async fn an_add_follows_new_seasons_unless_it_monitors_none() {
            let tvdb = TvdbId::try_from(RESOLVED_TVDB).expect("tvdb");
            let listed = |season_number, aired_at| EpisodeDetail {
                season_number,
                episode_number: 1,
                absolute_number: None,
                title: None,
                aired_at,
                overview: None,
            };
            let mut stored = Vec::new();
            for (monitored, season_monitor) in [
                (true, SeasonMonitor::LatestOnly),
                (true, SeasonMonitor::All),
                (true, SeasonMonitor::None),
                (false, SeasonMonitor::All),
            ] {
                let fake = add_fake(true, 1).with_episodes(
                    tvdb,
                    vec![listed(1, Some(Timestamp::UNIX_EPOCH)), listed(2, None)],
                );
                let seeded = collaborators_over(fake).await;
                let series = seeded
                    .collaborators
                    .add(
                        &AddSeries {
                            monitored,
                            season_monitor,
                            ..add_request(TMDB_ID, seeded.root_id, seeded.profile_id)
                        },
                        Timestamp::now(),
                    )
                    .await
                    .expect("add");
                let storage = seeded.collaborators.storage();
                let seasons = storage
                    .seasons()
                    .by_series(series.id)
                    .await
                    .expect("seasons");
                stored.push((
                    storage
                        .series()
                        .monitors_new_seasons(series.id)
                        .await
                        .expect("the switch"),
                    seasons
                        .iter()
                        .map(|season| season.monitored)
                        .collect::<Vec<_>>(),
                ));
                storage.close().await;
            }

            assert_eq!(
                vec![
                    (Some(true), vec![true, true]),
                    (Some(true), vec![true, true]),
                    (Some(false), vec![false, false]),
                    (Some(false), vec![false, false]),
                ],
                stored,
                "the latest season that aired and the one still to come, all of them, or none",
            );
        }

        #[tokio::test]
        async fn add_by_tmdb_id_without_a_cross_ref_is_a_clear_error() {
            let (collaborators, root_id, profile_id, _dir) = collaborators(false).await;
            let err = collaborators
                .add(&add_request(TMDB_ID, root_id, profile_id), Timestamp::now())
                .await
                .expect_err("a tmdb id with no tvdb cross-ref must fail visibly");
            assert!(
                matches!(err, ImportError::MetadataNotFound { .. }),
                "expected MetadataNotFound, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn episodes_of_an_unknown_series_is_series_not_found() {
            let (collaborators, _root_id, _profile_id, _dir) = collaborators(true).await;
            let err = collaborators
                .episodes(9_999)
                .await
                .expect_err("an unknown series has no episode list");
            assert!(
                matches!(err, ImportError::SeriesNotFound { id: 9_999 }),
                "expected SeriesNotFound, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn deleting_an_unknown_series_is_series_not_found() {
            let (collaborators, _root_id, _profile_id, _dir) = collaborators(true).await;
            let err = collaborators
                .delete(9_999, false)
                .await
                .expect_err("an unknown series cannot be deleted");
            assert!(
                matches!(err, ImportError::SeriesNotFound { id: 9_999 }),
                "expected SeriesNotFound, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn history_of_an_unknown_series_is_series_not_found() {
            let (collaborators, _root_id, _profile_id, _dir) = collaborators(true).await;
            let err = collaborators
                .history(9_999)
                .await
                .expect_err("an unknown series has no history");
            assert!(
                matches!(err, ImportError::SeriesNotFound { id: 9_999 }),
                "expected SeriesNotFound, got {err:?}",
            );
            collaborators.storage().close().await;
        }
    }

    mod refresh {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
        use jiff::{SignedDuration, Timestamp};

        use super::{dialling_cache, tv_profile};

        use std::sync::Arc;

        use tempfile::TempDir;

        use cider_api::series_routes::port::{SeriesLibrary, SeriesPatch};
        use cider_common::base_url::BaseUrl;
        use cider_core::{
            EpisodeDetail, LanguageCode, MediaType, QualityProfile, Series, SeriesDetail,
            SeriesStatus, TvdbId,
        };
        use cider_events::{BusConfig, EventBus};
        use cider_import::ImportError;
        use cider_metadata::SeriesMetadataProviderCore;
        use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
        use cider_storage::test_util::{TestStorage, storage};
        use cider_storage::{
            NewEpisode, NewQualityProfile, NewRootFolder, NewSeason, NewSeasonWithEpisodes,
            NewSeries, SeriesFilter, SeriesUpdate, Storage,
        };
        use cider_test_support::fake_script::FakeFailure;
        use cider_test_support::fake_series_metadata::{FakeSeriesMetadataProvider, SeriesCall};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        use crate::tv::TvCollaborators;

        const SERIES_TVDB: u32 = 81_189;

        struct RefreshStub {
            status: SeriesStatus,
            network: Option<String>,
            original_language: Option<String>,
            episodes: Vec<EpisodeDetail>,
        }

        fn refresh_fake(stub: RefreshStub) -> FakeSeriesMetadataProvider {
            let id = TvdbId::try_from(SERIES_TVDB).expect("tvdb");
            FakeSeriesMetadataProvider::new()
                .with_series(
                    id,
                    SeriesDetail {
                        title: "Breaking Bad (Remastered)".to_owned(),
                        original_title: None,
                        year: Some(2008),
                        status: stub.status,
                        overview: Some("Refreshed synopsis.".to_owned()),
                        imdb_id: None,
                        tmdb_id: None,
                        tvdb_id: Some(id),
                        genres: Vec::new(),
                        network: stub.network,
                        poster_url: url::Url::parse("https://image.example/new-poster.jpg").ok(),
                        backdrop_url: url::Url::parse("https://image.example/new-backdrop.jpg")
                            .ok(),
                        original_language: stub.original_language,
                        trailer_key: None,
                        cast: Vec::new(),
                        certification: None,
                    },
                )
                .with_episodes(id, stub.episodes)
        }

        fn episode(season: u16, number: u16) -> EpisodeDetail {
            EpisodeDetail {
                season_number: season,
                episode_number: number,
                absolute_number: Some(number),
                title: Some(format!("S{season:02}E{number:02}")),
                aired_at: Some(Timestamp::now()),
                overview: None,
            }
        }

        async fn seed(stub: RefreshStub) -> (TvCollaborators, Series, TempDir) {
            seed_over(Arc::new(refresh_fake(stub))).await
        }

        async fn seed_over(
            provider: Arc<dyn SeriesMetadataProviderCore>,
        ) -> (TvCollaborators, Series, TempDir) {
            let TestStorage { storage, dir } = storage().await;
            let now = Timestamp::now();
            let root = storage
                .root_folders()
                .create(&NewRootFolder {
                    path: "/tv".to_owned(),
                    media_type: MediaType::Tv,
                    created_at: now,
                })
                .await
                .expect("root");
            let profile = storage
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile: tv_profile(),
                    created_at: now,
                })
                .await
                .expect("profile");
            let series = storage
                .series()
                .create_with_children(
                    &NewSeries {
                        tvdb_id: TvdbId::try_from(SERIES_TVDB).expect("tvdb"),
                        tmdb_id: None,
                        imdb_id: None,
                        title: "Breaking Bad".to_owned(),
                        original_title: None,
                        original_language: LanguageCode::parse("en"),
                        year: Some(2008),
                        status: SeriesStatus::Ended,
                        overview: Some("Original synopsis.".to_owned()),
                        network: Some("AMC".to_owned()),
                        poster_url: url::Url::parse("https://image.example/old-poster.jpg").ok(),
                        backdrop_url: None,
                        quality_profile_id: profile.id,
                        root_folder_id: root.id,
                        path: None,
                        added_at: now,
                    },
                    &[NewSeasonWithEpisodes {
                        season: NewSeason {
                            series_id: 0,
                            number: 1,
                            monitored: true,
                        },
                        episodes: vec![NewEpisode {
                            series_id: 0,
                            season_id: 0,
                            number: 1,
                            absolute_number: Some(1),
                            title: Some("Pilot".to_owned()),
                            aired_at: None,
                            monitored: true,
                        }],
                    }],
                )
                .await
                .expect("seed series");
            let (event_bus, _dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            let collaborators = TvCollaborators::from_parts(
                storage,
                provider,
                Arc::new(event_bus),
                dialling_cache(),
            );
            (collaborators, series, dir)
        }

        #[tokio::test]
        async fn a_series_refresh_after_a_cached_read_fetches_tmdb_again() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(format!("/3/find/{SERIES_TVDB}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tv_results": [{ "id": 1396 }]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/3/tv/1396"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "name": "Breaking Bad",
                    "status": "Ended",
                    "seasons": [{ "season_number": 1 }]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/3/tv/1396/season/1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "episodes": [{ "season_number": 1, "episode_number": 1, "name": "Pilot" }]
                })))
                .expect(2)
                .mount(&server)
                .await;
            let tmdb = TmdbProvider::create(
                TmdbConfig::new("test-key".to_owned())
                    .expect("config")
                    .with_base_urls(
                        BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url"),
                        url::Url::parse("https://image.example/").expect("image url"),
                    ),
            )
            .expect("provider");
            let (collaborators, series, _dir) = seed_over(Arc::new(tmdb)).await;

            collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("the first refresh");
            collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("the second refresh");
        }

        // Refresh updates status / network / art and reports the correct
        // new-season / new-episode counts against a provider that returns an
        // extra season.
        #[tokio::test]
        async fn refresh_series_updates_metadata_and_reports_new_season_counts() {
            let stub = RefreshStub {
                status: SeriesStatus::Continuing,
                network: Some("Netflix".to_owned()),
                original_language: Some("ko".to_owned()),
                // Season 1 (already stored) + a brand-new season 2 (two episodes).
                episodes: vec![episode(1, 1), episode(2, 1), episode(2, 2)],
            };
            let (collaborators, series, _dir) = seed(stub).await;

            let refreshed = collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("refresh_series");

            assert_eq!(
                SeriesStatus::Continuing,
                refreshed.series.status,
                "status is refreshed from the provider",
            );
            assert_eq!(
                Some("Netflix".to_owned()),
                refreshed.series.network,
                "network is refreshed from the provider",
            );
            assert_eq!(
                url::Url::parse("https://image.example/new-poster.jpg").ok(),
                refreshed.series.poster_url,
                "artwork is refreshed from the provider",
            );
            assert_eq!(
                LanguageCode::parse("ko"),
                refreshed.series.original_language,
                "a supplied original language overwrites the stored one",
            );
            assert_eq!(1, refreshed.new_seasons, "season 2 is the one new season");
            assert_eq!(2, refreshed.new_episodes, "season 2's two episodes are new");

            assert_eq!(
                2,
                collaborators
                    .storage()
                    .seasons()
                    .by_series(series.id)
                    .await
                    .expect("seasons")
                    .len(),
                "the new season landed alongside the existing one",
            );
            assert_eq!(
                3,
                collaborators
                    .storage()
                    .episodes()
                    .by_series(series.id)
                    .await
                    .expect("episodes")
                    .len(),
                "the two new episodes landed alongside the existing one",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn a_refresh_without_an_original_language_keeps_the_stored_one() {
            let stub = RefreshStub {
                status: SeriesStatus::Continuing,
                network: None,
                original_language: None,
                episodes: vec![episode(1, 1)],
            };
            let (collaborators, series, _dir) = seed(stub).await;

            let refreshed = collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("refresh_series");
            let stored = collaborators
                .storage()
                .series()
                .by_id(series.id)
                .await
                .expect("by_id")
                .expect("series persisted");

            assert_eq!(
                (LanguageCode::parse("en"), LanguageCode::parse("en")),
                (refreshed.series.original_language, stored.original_language),
                "a refresh whose detail has no original language keeps the stored one",
            );
            collaborators.storage().close().await;
        }

        async fn follow_by_the_switch_alone(storage: &Storage, series_id: i64) {
            storage
                .series()
                .set_new_seasons_monitored(series_id, true, Timestamp::now())
                .await
                .expect("the switch goes on");
            let season = storage
                .seasons()
                .by_series(series_id)
                .await
                .expect("seasons")[0]
                .id;
            storage
                .seasons()
                .set_monitored_with_episodes(season, false)
                .await
                .expect("season 1 goes off");
        }

        async fn followed_then_refreshed(
            stored: SeriesStatus,
            answer: RefreshStub,
        ) -> (Option<bool>, Vec<(u16, bool)>) {
            let (collaborators, series, _dir) = seed(answer).await;
            follow_by_the_switch_alone(collaborators.storage(), series.id).await;
            collaborators
                .storage()
                .series()
                .update(
                    series.id,
                    &SeriesUpdate {
                        status: Some(stored),
                        ..SeriesUpdate::default()
                    },
                )
                .await
                .expect("the stored status");
            collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("refresh_series");
            let followed = following(&collaborators, series.id).await;
            collaborators.storage().close().await;
            followed
        }

        #[tokio::test]
        async fn a_new_season_follows_the_switch_of_a_series_that_had_not_ended() {
            for answered in [SeriesStatus::Continuing, SeriesStatus::Ended] {
                assert_eq!(
                    (Some(true), vec![(1, false), (2, true)]),
                    followed_then_refreshed(
                        SeriesStatus::Continuing,
                        RefreshStub {
                            status: answered,
                            ..new_season_stub()
                        },
                    )
                    .await,
                    "the page promised the season, also when it is the last: {answered:?}",
                );
            }
        }

        #[tokio::test]
        async fn a_season_listed_while_the_series_is_ended_arrives_unmonitored() {
            assert_eq!(
                (Some(true), vec![(1, false), (2, false)]),
                followed_then_refreshed(
                    SeriesStatus::Ended,
                    RefreshStub {
                        status: SeriesStatus::Ended,
                        ..new_season_stub()
                    },
                )
                .await,
                "an ended series shows no switch, so it follows nothing",
            );
        }

        #[tokio::test]
        async fn a_series_back_from_ended_follows_its_seasons_yet_to_start() {
            let since = seasons_since();
            let listed_while_ended = RefreshStub {
                status: SeriesStatus::Ended,
                network: None,
                original_language: None,
                episodes: since
                    .episodes
                    .iter()
                    .filter(|episode| episode.season_number <= 3)
                    .map(|episode| EpisodeDetail {
                        aired_at: None,
                        ..episode.clone()
                    })
                    .collect(),
            };
            let (collaborators, series, _dir) = seed(listed_while_ended).await;
            follow_by_the_switch_alone(collaborators.storage(), series.id).await;
            collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("seasons 2 and 3 are listed, the series still ended");
            let back = TvCollaborators::from_parts(
                collaborators.storage().clone(),
                Arc::new(refresh_fake(since)),
                Arc::new(
                    EventBus::start(BusConfig::default(), Vec::new())
                        .expect("event bus")
                        .0,
                ),
                dialling_cache(),
            );
            let before = following(&back, series.id).await;

            back.refresh_series(series.id, Timestamp::now())
                .await
                .expect("the series goes on");

            assert_eq!(
                [
                    vec![(1, false), (2, false), (3, false)],
                    vec![(1, false), (2, false), (3, true), (4, true)],
                ],
                [before.1, following(&back, series.id).await.1],
                "season 2 aired meanwhile, so it stays off; seasons 3 and 4 have yet to start",
            );
            back.storage().close().await;
        }

        #[tokio::test]
        async fn refresh_leaves_a_new_season_unmonitored_while_new_seasons_is_off() {
            let (collaborators, series, _dir) = seed(new_season_stub()).await;

            assert!(
                !new_season_monitored_after_refresh(&collaborators, series.id).await,
                "season 1 is monitored, and the new season still arrives unmonitored",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn the_list_names_a_season_the_provider_dates_no_episode_of() {
            let stub = RefreshStub {
                status: SeriesStatus::Continuing,
                network: None,
                original_language: None,
                episodes: vec![
                    episode(1, 1),
                    EpisodeDetail {
                        aired_at: None,
                        ..episode(2, 1)
                    },
                ],
            };
            let (collaborators, series, _dir) = seed(stub).await;
            let announced = || async {
                collaborators
                    .list(&SeriesFilter::default())
                    .await
                    .expect("list")
                    .into_iter()
                    .map(|row| row.announced_season)
                    .collect::<Vec<_>>()
            };

            let before = announced().await;
            collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("refresh");

            assert_eq!(
                [vec![Some(1)], vec![Some(2)]],
                [before, announced().await],
                "the refresh dates season 1 and lists season 2 with no date",
            );
            collaborators.storage().close().await;
        }

        // A provider payload with a duplicate (season, episode) does not
        // abort the refresh — the duplicate is absorbed and no extra row lands.
        #[tokio::test]
        async fn refresh_series_absorbs_a_duplicate_provider_episode() {
            let stub = RefreshStub {
                status: SeriesStatus::Continuing,
                network: None,
                original_language: None,
                // Season 1 / episode 1 (already stored) listed twice.
                episodes: vec![episode(1, 1), episode(1, 1)],
            };
            let (collaborators, series, _dir) = seed(stub).await;

            let refreshed = collaborators
                .refresh_series(series.id, Timestamp::now())
                .await
                .expect("a duplicate provider episode must not abort the refresh");
            assert_eq!(
                0, refreshed.new_episodes,
                "the duplicate of an existing episode inserts no new row",
            );
            assert_eq!(
                1,
                collaborators
                    .storage()
                    .episodes()
                    .by_series(series.id)
                    .await
                    .expect("episodes")
                    .len(),
                "exactly one episode remains despite the duplicate payload",
            );
            collaborators.storage().close().await;
        }

        // What the provider lists by the time the switch is flipped: season 1,
        // the only one stored, season 2, which came out since, season 3, which
        // starts tomorrow, and season 4 with no date.
        fn seasons_since() -> RefreshStub {
            let airing = |season, aired_at| EpisodeDetail {
                aired_at,
                ..episode(season, 1)
            };
            let tomorrow = Timestamp::now() + SignedDuration::from_hours(24);
            RefreshStub {
                status: SeriesStatus::Continuing,
                network: None,
                original_language: None,
                episodes: vec![
                    airing(1, Some(Timestamp::UNIX_EPOCH)),
                    airing(2, Some(Timestamp::UNIX_EPOCH)),
                    airing(3, Some(tomorrow)),
                    airing(4, None),
                ],
            }
        }

        async fn set_new_seasons(
            collaborators: &TvCollaborators,
            series_id: i64,
            on: bool,
        ) -> Result<Option<Series>, ImportError> {
            let patch = SeriesPatch {
                new_seasons: Some(on),
                ..SeriesPatch::default()
            };
            collaborators.update(series_id, &patch).await
        }

        async fn following(
            collaborators: &TvCollaborators,
            series_id: i64,
        ) -> (Option<bool>, Vec<(u16, bool)>) {
            let storage = collaborators.storage();
            let seasons = storage
                .seasons()
                .by_series(series_id)
                .await
                .expect("seasons");
            (
                storage
                    .series()
                    .monitors_new_seasons(series_id)
                    .await
                    .expect("the switch"),
                seasons
                    .iter()
                    .map(|season| (season.number, season.monitored))
                    .collect(),
            )
        }

        #[tokio::test]
        async fn switching_on_never_fetches_a_season_that_aired_while_the_series_was_not_followed()
        {
            let (collaborators, series, _dir) = seed(seasons_since()).await;
            let id = series.id;
            collaborators
                .storage()
                .series()
                .set_series_monitored(id, false)
                .await
                .expect("the series is not followed");

            set_new_seasons(&collaborators, id, true)
                .await
                .expect("the switch goes on");
            collaborators
                .refresh_series(id, Timestamp::now())
                .await
                .expect("the next sync");

            assert_eq!(
                (
                    Some(true),
                    vec![(1, false), (2, false), (3, true), (4, true)]
                ),
                following(&collaborators, id).await,
                "season 2 came out unseen, so it stays off; the ones yet to start go on",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn switching_on_changes_nothing_while_the_series_cannot_be_read() {
            let provider = refresh_fake(seasons_since())
                .failing(SeriesCall::Series, FakeFailure::Unreachable(String::new()));
            let (collaborators, series, _dir) = seed_over(Arc::new(provider)).await;
            let profile = collaborators
                .storage()
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile: QualityProfile {
                        name: "Another".to_owned(),
                        ..tv_profile()
                    },
                    created_at: Timestamp::now(),
                })
                .await
                .expect("another profile");
            let patch = SeriesPatch {
                monitored: Some(false),
                new_seasons: Some(true),
                quality_profile_id: Some(profile.id),
                root_folder_id: None,
            };

            let refused = collaborators
                .update(series.id, &patch)
                .await
                .expect_err("the read fails the switch");

            assert!(
                matches!(refused, ImportError::Metadata(_)),
                "expected the provider's failure, got {refused:?}",
            );
            let stored = collaborators
                .storage()
                .series()
                .by_id(series.id)
                .await
                .expect("by_id");
            assert_eq!(
                (Some(series.clone()), (Some(false), vec![(1, true)])),
                (stored, following(&collaborators, series.id).await),
                "a failed switch leaves the whole patch unwritten",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn only_switching_on_reads_the_series_again() {
            let provider = refresh_fake(seasons_since());
            let (collaborators, series, _dir) = seed_over(Arc::new(provider.clone())).await;
            let mut reads = Vec::new();
            for on in [true, true, false, false] {
                set_new_seasons(&collaborators, series.id, on)
                    .await
                    .expect("the switch");
                reads.push(provider.calls(SeriesCall::Series));
            }

            assert_eq!(
                vec![1, 1, 1, 1],
                reads,
                "on again, off and off again read nothing"
            );
            assert_eq!(
                (
                    Some(false),
                    vec![(1, true), (2, false), (3, false), (4, false)]
                ),
                following(&collaborators, series.id).await,
                "off again, the ones yet to start go off and season 1 stays on",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn new_seasons_of_an_unknown_series_is_none() {
            let (collaborators, _series, _dir) = seed(seasons_since()).await;
            assert_eq!(
                None,
                set_new_seasons(&collaborators, 9_999, true)
                    .await
                    .expect("no such series"),
                "a series the library lacks is none, not an error",
            );
            collaborators.storage().close().await;
        }

        async fn new_season_monitored_after_refresh(
            collaborators: &TvCollaborators,
            series_id: i64,
        ) -> bool {
            collaborators
                .refresh_series(series_id, Timestamp::now())
                .await
                .expect("refresh_series");
            collaborators
                .storage()
                .seasons()
                .by_series(series_id)
                .await
                .expect("seasons")
                .into_iter()
                .find(|season| season.number == 2)
                .expect("season 2 landed")
                .monitored
        }

        fn new_season_stub() -> RefreshStub {
            RefreshStub {
                status: SeriesStatus::Continuing,
                network: None,
                original_language: None,
                episodes: vec![episode(1, 1), episode(2, 1)],
            }
        }
    }

    // End-to-end targeted search over a wiremock indexer that returns results only for the BARE title (`t=search`) and nothing for the season-pack `t=tvsearch` — the shape a text tracker exhibits.
    mod targeted_search {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
        use jiff::Timestamp;

        use super::{dialling_cache, tv_profile};

        use std::collections::BTreeSet;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        use tempfile::TempDir;
        use url::Url;
        use wiremock::matchers::{body_string_contains, method, path, query_param};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        use cider_api::SearchMissingSummary;
        use cider_api::series_routes::port::{SearchScope, SeriesLibrary};
        use cider_core::{
            EpisodeHistoryKind, GrabStatus, GrabTargetKind, Language, LanguageCode, MediaType,
            ProfileLanguage, QualityProfile, QualityTier, SeriesAlias, TrackerKind,
        };
        use cider_download::DownloadClientKind;
        use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
        use cider_import::ImportError;
        use cider_search::{AdapterCache, GrabRelease, IndexerFailureView, ReleaseSearchView};
        use cider_storage::test_util::{self, Placement, TestStorage, storage};
        use cider_storage::{
            GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewIndexer, NewQualityProfile,
            NewRootFolder, NewSeason, NewSeries, Storage,
        };
        use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;
        use cider_test_support::mocks::{
            EMPTY_FEED, FeedItem, NEWZNAB_ERROR_REASON, feed, mount_search, newznab_error_mock,
            torznab_item,
        };

        use crate::acquire::shared::test::{
            SOULSEEK_URL, qbit_adds, recorded_clients, seed_client,
        };
        use crate::tv::TvCollaborators;

        async fn bare_only_mock() -> MockServer {
            let server = MockServer::start().await;
            let search_body = feed(&[
                torznab_item(
                    "X-Men.97.S02E01.1080p.WEB-DL.x264-FLUX",
                    "magnet:?xt=urn:btih:5202e011111111111111111111111111111111ab",
                    5040,
                ),
                torznab_item(
                    "X-Men.97.S01E05.1080p.WEB-DL.x264-FLUX",
                    "magnet:?xt=urn:btih:5105e055555555555555555555555555555555cd",
                    5040,
                ),
            ]);
            mount_search(&server, None, &search_body, None).await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "tvsearch"))
                .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_FEED))
                .mount(&server)
                .await;
            server
        }

        // The series title carries an apostrophe so the bare query is proven to clean it to `X-Men 97`.
        async fn seed(indexer: &MockServer, monitored: bool) -> (TvCollaborators, i64, TempDir) {
            seed_titled(indexer, "X-Men '97", Some(2024), 2, monitored).await
        }

        async fn seed_titled(
            indexer: &MockServer,
            title: &str,
            year: Option<u16>,
            season_number: u16,
            monitored: bool,
        ) -> (TvCollaborators, i64, TempDir) {
            seed_profiled(
                indexer,
                title,
                year,
                season_number,
                monitored,
                tv_profile(),
                None,
            )
            .await
        }

        async fn seed_profiled(
            indexer: &MockServer,
            title: &str,
            year: Option<u16>,
            season_number: u16,
            monitored: bool,
            profile: QualityProfile,
            original_language: Option<LanguageCode>,
        ) -> (TvCollaborators, i64, TempDir) {
            let TestStorage { storage, dir } = storage().await;
            let now = Timestamp::now();
            let root = storage
                .root_folders()
                .create(&NewRootFolder {
                    path: "/tv".to_owned(),
                    media_type: MediaType::Tv,
                    created_at: now,
                })
                .await
                .expect("root");
            let profile = storage
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile,
                    created_at: now,
                })
                .await
                .expect("profile");
            let series = storage
                .series()
                .create(&NewSeries {
                    original_language,
                    year,
                    added_at: now,
                    ..test_util::new_series(
                        424_242,
                        title,
                        Placement {
                            root_folder_id: root.id,
                            quality_profile_id: profile.id,
                        },
                    )
                })
                .await
                .expect("series");
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id: series.id,
                    number: season_number,
                    monitored,
                })
                .await
                .expect("season");
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number: 1,
                    absolute_number: Some(20),
                    title: Some("Episode 1".to_owned()),
                    aired_at: Some(now),
                    monitored,
                })
                .await
                .expect("episode");
            storage
                .indexers()
                .create(&NewIndexer {
                    created_at: now.as_second(),
                    ..test_util::new_indexer(
                        "text-tracker",
                        TrackerKind::Torznab,
                        &format!("{}/api", indexer.uri()),
                        &[5040],
                    )
                })
                .await
                .expect("indexer");
            let (event_bus, _dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            let collaborators = TvCollaborators::from_parts(
                storage,
                Arc::new(FakeSeriesMetadataProvider::new()),
                Arc::new(event_bus),
                dialling_cache(),
            );
            (collaborators, series.id, dir)
        }

        #[tokio::test]
        async fn season_scope_surfaces_the_bare_title_release_and_drops_the_wrong_season() {
            let indexer = bare_only_mock().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;

            let releases = collaborators
                .search(series_id, SearchScope::Season(2))
                .await
                .expect("targeted search")
                .releases;

            // Only the bare-title query returns anything (the season-pack
            // `t=tvsearch` is empty), and the per-scope filter drops the
            // season-1 release, so exactly the season-2 release surfaces.
            assert_eq!(
                1,
                releases.len(),
                "exactly the season-2 release surfaces: {:?}",
                releases.iter().map(|r| &r.title).collect::<Vec<_>>(),
            );
            assert!(
                releases[0].title.contains("S02E01"),
                "the surfaced release is the season-2 one: {}",
                releases[0].title,
            );
            collaborators.storage().close().await;
        }

        // A manual season-scope search is an explicit operator action, so it
        // must query the indexer for every episode in the season regardless of
        // the monitored flag — `monitored` governs only the automatic loops.
        #[tokio::test]
        async fn season_scope_searches_even_when_the_season_is_unmonitored() {
            let indexer = bare_only_mock().await;
            let (collaborators, series_id, _dir) = seed(&indexer, false).await;

            let releases = collaborators
                .search(series_id, SearchScope::Season(2))
                .await
                .expect("targeted search")
                .releases;

            assert_eq!(
                1,
                releases.len(),
                "the season-2 release surfaces despite the unmonitored season: {:?}",
                releases.iter().map(|r| &r.title).collect::<Vec<_>>(),
            );
            assert!(
                releases[0].title.contains("S02E01"),
                "the surfaced release is the season-2 one: {}",
                releases[0].title,
            );
            collaborators.storage().close().await;
        }

        async fn picker_mock(titles: &[&str]) -> MockServer {
            let server = MockServer::start().await;
            let links: Vec<String> = (0..titles.len())
                .map(|index| format!("magnet:?xt=urn:btih:{index:040x}"))
                .collect();
            let items: Vec<FeedItem<'_>> = titles
                .iter()
                .zip(&links)
                .map(|(title, link)| torznab_item(title, link, 5040))
                .collect();
            let body = feed(&items);
            for kind in ["search", "tvsearch"] {
                Mock::given(method("GET"))
                    .and(path("/api"))
                    .and(query_param("t", kind))
                    .respond_with(ResponseTemplate::new(200).set_body_string(body.clone()))
                    .mount(&server)
                    .await;
            }
            server
        }

        // An operator took exactly this result from the picker for The Terror in
        // production: the picker narrows by parsed season/episode only, so
        // another show whose title contains the series title is offered as a
        // release of it.
        #[tokio::test]
        async fn the_picker_does_not_offer_another_show_whose_title_contains_the_series_title() {
            let indexer = picker_mock(&[
                "Outback Terror The Falconio Murder S01E01 1080p WEB H264-SuckMyNonFict",
                "The.Terror.S01E01.1080p.WEB-DL.x264-GRP",
            ])
            .await;
            let (collaborators, series_id, _dir) =
                seed_titled(&indexer, "The Terror", Some(2018), 1, true).await;

            let releases = collaborators
                .search(series_id, SearchScope::Season(1))
                .await
                .expect("targeted search")
                .releases;

            assert_eq!(
                vec!["The.Terror.S01E01.1080p.WEB-DL.x264-GRP"],
                releases
                    .iter()
                    .map(|r| r.title.as_str())
                    .collect::<Vec<_>>(),
                "only the series' own release is offered",
            );
            collaborators.storage().close().await;
        }

        // An indexer that fails hides none of the others' releases, and the
        // picker names it, so the operator sees whose releases are missing.
        #[tokio::test]
        async fn the_picker_names_a_failed_indexer_beside_the_releases_of_the_others() {
            let indexer = picker_mock(&["The.Terror.S01E01.1080p.WEB-DL.x264-GRP"]).await;
            let broken = newznab_error_mock().await;
            let (collaborators, series_id, _dir) =
                seed_titled(&indexer, "The Terror", Some(2018), 1, true).await;
            collaborators
                .storage()
                .indexers()
                .create(&NewIndexer {
                    created_at: 0,
                    ..test_util::new_indexer(
                        "broken",
                        TrackerKind::Torznab,
                        &format!("{}/api", broken.uri()),
                        &[5040],
                    )
                })
                .await
                .expect("the broken indexer is stored");

            let found = collaborators
                .search(series_id, SearchScope::Season(1))
                .await
                .expect("targeted search");

            assert_eq!(
                (
                    vec!["The.Terror.S01E01.1080p.WEB-DL.x264-GRP"],
                    vec![IndexerFailureView {
                        indexer: "broken".to_owned(),
                        reason: NEWZNAB_ERROR_REASON.to_owned(),
                    }],
                ),
                (
                    found
                        .releases
                        .iter()
                        .map(|release| release.title.as_str())
                        .collect::<Vec<_>>(),
                    found.failures,
                ),
                "the answering indexer's release is offered and the failed indexer named once",
            );
            collaborators.storage().close().await;
        }

        // The season query finds a torrent copy and the bare-title query a
        // Usenet copy of one episode at one score: Usenet wins the tie, so the
        // copy found second is listed first.
        #[tokio::test]
        async fn the_picker_lists_a_usenet_copy_before_a_torrent_copy_of_equal_score() {
            const TITLE: &str = "The.Terror.S01E01.1080p.WEB-DL.x264-GRP";
            let item = |link: &'static str, kind: &'static str, seeders: Option<u32>| {
                feed(&[FeedItem {
                    kind: Some(kind),
                    seeders,
                    ..torznab_item(TITLE, link, 5040)
                }])
            };
            let torrents = answering_only(
                "tvsearch",
                &item(
                    "magnet:?xt=urn:btih:5101e011111111111111111111111111111111ab",
                    "application/x-bittorrent",
                    Some(150),
                ),
            )
            .await;
            let usenet = answering_only(
                "search",
                &item(
                    "http://indexer.example/getnzb/1.nzb",
                    "application/x-nzb",
                    None,
                ),
            )
            .await;
            let (collaborators, series_id, _dir) =
                seed_titled(&torrents, "The Terror", Some(2018), 1, true).await;
            collaborators
                .storage()
                .indexers()
                .create(&test_util::new_indexer(
                    "usenet",
                    TrackerKind::Newznab,
                    &format!("{}/api", usenet.uri()),
                    &[5040],
                ))
                .await
                .expect("the Usenet indexer is stored");

            let releases = collaborators
                .search(series_id, SearchScope::Season(1))
                .await
                .expect("targeted search")
                .releases;

            let totals: BTreeSet<i32> = releases.iter().map(|r| r.score.total).collect();
            assert_eq!(
                (vec!["usenet", "text-tracker"], 1),
                (
                    releases
                        .iter()
                        .map(|r| r.served_by.as_str())
                        .collect::<Vec<_>>(),
                    totals.len(),
                ),
                "both copies score alike and the Usenet copy is listed first",
            );
            collaborators.storage().close().await;
        }

        async fn answering_only(form: &str, body: &str) -> MockServer {
            let server = MockServer::start().await;
            for kind in ["search", "tvsearch"] {
                let body = if kind == form { body } else { EMPTY_FEED };
                Mock::given(method("GET"))
                    .and(path("/api"))
                    .and(query_param("t", kind))
                    .respond_with(ResponseTemplate::new(200).set_body_string(body))
                    .mount(&server)
                    .await;
            }
            server
        }

        // The picker cuts every indexer at its budget and waits a grace past it,
        // so an indexer still running then is reported as timed out, never lost
        // with the query the budget would otherwise drop.
        #[tokio::test]
        async fn the_tv_picker_reports_an_indexer_its_budget_cut_as_timed_out() {
            use std::time::Duration;

            use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

            const BUDGET: Duration = Duration::from_secs(1);
            let (feed, mut asks) = stalled_feed();
            let slow = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api"))
                .respond_with(feed)
                .mount(&slow)
                .await;
            let (collaborators, series_id, _dir) =
                seed_titled(&slow, "The Terror", Some(2018), 1, true).await;
            let picker = super::super::TvPicker {
                storage: collaborators.storage(),
                adapter_cache: collaborators.adapter_cache(),
                series: collaborators
                    .storage()
                    .series()
                    .by_id(series_id)
                    .await
                    .expect("series read")
                    .expect("the seeded series"),
                scope: SearchScope::Season(1),
                scoped: vec![(1, 1)],
                scoped_titles: Vec::new(),
                index: std::iter::empty::<(u16, &cider_core::Episode)>().collect(),
                profile: tv_profile(),
            };

            let queries = picker.queries();

            let _frozen = freeze_clock();
            let super::super::Found { failures, .. } = step_once_asked(
                picker.search(&queries, BUDGET),
                &mut asks,
                queries.len(),
                BUDGET + Duration::from_millis(1),
            )
            .await;

            assert_eq!(
                vec![IndexerFailureView {
                    indexer: "text-tracker".to_owned(),
                    reason: "deadline has elapsed".to_owned(),
                }],
                ReleaseSearchView::new(Vec::new(), failures).failures,
                "the indexer the budget cut is reported as timed out",
            );
            collaborators.storage().close().await;
        }

        // The spin-off's season pack was offered, and taken in production, as a
        // Stranger Things season 1 pack.
        #[tokio::test]
        async fn the_picker_does_not_offer_a_spin_off_pack_extending_the_series_title() {
            let indexer = picker_mock(&[
                "Stranger Things Tales from 85 S01 Season 1 1080p NF WEBRip AAC5.1 10bits x265-R",
                "Stranger.Things.S01.1080p.NF.WEB-DL.DDP5.1.x264-GRP",
            ])
            .await;
            let (collaborators, series_id, _dir) =
                seed_titled(&indexer, "Stranger Things", Some(2016), 1, true).await;

            let releases = collaborators
                .search(series_id, SearchScope::Season(1))
                .await
                .expect("targeted search")
                .releases;

            assert_eq!(
                vec!["Stranger.Things.S01.1080p.NF.WEB-DL.DDP5.1.x264-GRP"],
                releases
                    .iter()
                    .map(|r| r.title.as_str())
                    .collect::<Vec<_>>(),
                "only the series' own season pack is offered",
            );
            collaborators.storage().close().await;
        }

        // ROKU numbers Great Greek Myths otherwise than TMDB, and writes the
        // episode title after the number.
        #[tokio::test]
        async fn an_episode_scope_offers_the_release_its_title_names_and_not_its_number() {
            const ROKU_HADES: &str = "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264";
            const ROKU_PROMETHEUS: &str = "Great.Greek.Myths.2015.S01E06.Prometheus.The.Rebel.of.Olympus.1080p.ROKU.WEB-DL.AAC2.0.H.264";
            let indexer = picker_mock(&[ROKU_HADES, ROKU_PROMETHEUS]).await;
            let (collaborators, series_id, _dir) =
                seed_titled(&indexer, "Great Greek Myths", Some(2015), 1, true).await;
            let storage = collaborators.storage();
            let season_id = storage
                .seasons()
                .by_series(series_id)
                .await
                .expect("seasons")[0]
                .id;
            let mut prometheus = None;
            for (number, title) in [
                (3, "Prometheus, The Rebel of Olympus"),
                (4, "Hades, A Reluctant King"),
                (6, "Apollo, Shadow and Light"),
            ] {
                let episode = storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id,
                        season_id,
                        number,
                        absolute_number: None,
                        title: Some(title.to_owned()),
                        aired_at: Some(Timestamp::now()),
                        monitored: true,
                    })
                    .await
                    .expect("episode");
                if number == 3 {
                    prometheus = Some(episode.id);
                }
            }

            let releases = collaborators
                .search(
                    series_id,
                    SearchScope::Episode(prometheus.expect("E03 is seeded")),
                )
                .await
                .expect("targeted search")
                .releases;

            assert_eq!(
                vec![ROKU_PROMETHEUS],
                releases
                    .iter()
                    .map(|r| r.title.as_str())
                    .collect::<Vec<_>>(),
                "cider's E03 is Prometheus, which ROKU numbers S01E06; ROKU's S01E03 is Hades, cider's E04",
            );
            collaborators.storage().close().await;
        }

        // MVGroup names Great Greek Myths' second season by that season's own
        // title, a name only the operator's alias tells cider is the series.
        #[tokio::test]
        async fn a_season_scope_offers_a_release_its_alias_names_once_the_alias_is_set() {
            const ILIAD: &str = "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
            let indexer = picker_mock(&[ILIAD]).await;
            let (collaborators, series_id, _dir) =
                seed_titled(&indexer, "Great Greek Myths", Some(2016), 2, true).await;
            let offered = || async {
                collaborators
                    .search(series_id, SearchScope::Season(2))
                    .await
                    .expect("targeted search")
                    .releases
                    .into_iter()
                    .map(|release| release.title)
                    .collect::<Vec<_>>()
            };

            let without = offered().await;
            collaborators
                .storage()
                .series()
                .set_aliases(
                    series_id,
                    &[SeriesAlias::new("Great Greek Myths The Iliad", Some(2019)).expect("alias")],
                )
                .await
                .expect("set the alias");
            let with = offered().await;

            assert_eq!(
                (Vec::<String>::new(), vec![ILIAD.to_owned()]),
                (without, with),
                "the Iliad release is the series' season 2 only once its alias is set",
            );
            collaborators.storage().close().await;
        }

        // The second production wrong-language import: a
        // RuTracker dub with no original track, for an English-original series.
        // The `any` control shows the language cliff alone drops it.
        #[tokio::test]
        async fn the_tv_picker_drops_a_dub_only_release_an_any_profile_offers() {
            const DUB_ONLY: &str = "Ugly Americans / S1E1-14 (14) 1-17 (17) (Devin Clark, Aaron Augenblick) [2010-2012, WEB-DL 720p] Dub [Paramount Comedy] + MVO [2x2, Nice-Media] + Sub (Rus, Eng)";
            assert_eq!(
                Vec::<String>::new(),
                picker_titles(DUB_ONLY, "Ugly Americans", 1, english(), "en").await,
                "the dub-only release is refused under English",
            );
            assert_eq!(
                vec![DUB_ONLY.to_owned()],
                picker_titles(DUB_ONLY, "Ugly Americans", 1, ProfileLanguage::Any, "en").await,
                "an any profile offers the same release",
            );
        }

        #[tokio::test]
        async fn the_tv_picker_offers_a_release_carrying_the_original_track() {
            const WITH_ORIGINAL: &str =
                "Rick and Morty / S3E1-10 of 10 [2017, BDRip 1080p] VO + Original + Sub (Rus, Eng)";
            assert_eq!(
                vec![WITH_ORIGINAL.to_owned()],
                picker_titles(WITH_ORIGINAL, "Rick and Morty", 3, english(), "en").await,
                "a release carrying the original track is offered under English",
            );
        }

        #[tokio::test]
        async fn the_tv_picker_offers_a_release_in_the_series_original_language() {
            const KOREAN: &str = "Squid.Game.S01E01.1080p.NF.WEB-DL.KOREAN.DDP5.1.x264-GRP";
            assert_eq!(
                vec![KOREAN.to_owned()],
                picker_titles(KOREAN, "Squid Game", 1, english(), "ko").await,
                "a KOREAN release of a Korean-original series is offered under English",
            );
        }

        async fn picker_titles(
            release: &str,
            title: &str,
            season_number: u16,
            language: ProfileLanguage,
            original: &str,
        ) -> Vec<String> {
            let tiers = [
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ];
            let profile = QualityProfile {
                allowed: BTreeSet::from(tiers),
                preferred_order: tiers.to_vec(),
                language,
                ..tv_profile()
            };
            let indexer = picker_mock(&[release]).await;
            let (collaborators, series_id, _dir) = seed_profiled(
                &indexer,
                title,
                None,
                season_number,
                true,
                profile,
                LanguageCode::parse(original),
            )
            .await;
            let releases = collaborators
                .search(series_id, SearchScope::Season(season_number))
                .await
                .expect("targeted search")
                .releases;
            collaborators.storage().close().await;
            releases.into_iter().map(|release| release.title).collect()
        }

        fn english() -> ProfileLanguage {
            ProfileLanguage::Only(Language::English)
        }

        // The picker grabs unmonitored episodes, which only the grab's
        // per-episode coverage vouches for: an import tick settling between the
        // grab row and that coverage retires the grab unwanted.
        #[tokio::test]
        async fn a_manual_grab_admits_no_import_tick_until_its_coverage_is_recorded() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, false).await;
            let pushed = Arc::new(AtomicBool::new(false));
            let qbit = qbit_flagging_push(Arc::clone(&pushed)).await;
            collaborators
                .storage()
                .download_clients()
                .create(&test_util::new_download_client(
                    "qbit",
                    DownloadClientKind::Qbittorrent,
                    &qbit.uri(),
                ))
                .await
                .expect("download client");
            let returned = Arc::new(AtomicBool::new(false));
            let probe = tokio::spawn({
                let (storage, grab_returned) =
                    (collaborators.storage().clone(), Arc::clone(&returned));
                async move {
                    loop {
                        if grab_returned.load(Ordering::SeqCst) {
                            return false;
                        }
                        if pushed.load(Ordering::SeqCst) && storage.try_settled_grabs().is_some() {
                            return true;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            });

            collaborators
                .grab(
                    series_id,
                    None,
                    &GrabRelease {
                        release_id: "rid".to_owned(),
                        title: "X-Men.97.S02E01.1080p.WEB-DL.x264-FLUX".to_owned(),
                        download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                        indexer: None,
                    },
                    Timestamp::now(),
                )
                .await
                .expect("grab")
                .expect("the series exists");
            returned.store(true, Ordering::SeqCst);

            assert!(
                !probe.await.expect("probe task"),
                "no import tick settles between the grab row and its episode coverage",
            );
            collaborators.storage().close().await;
        }

        async fn manual_grab(
            collaborators: &TvCollaborators,
            series_id: i64,
            title: &str,
        ) -> Result<Option<String>, ImportError> {
            collaborators
                .grab(
                    series_id,
                    None,
                    &GrabRelease {
                        release_id: "rid".to_owned(),
                        title: title.to_owned(),
                        download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                        indexer: None,
                    },
                    Timestamp::now(),
                )
                .await
        }

        #[tokio::test]
        async fn a_manual_grab_whose_coverage_cannot_be_recorded_is_an_error() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, false).await;
            let storage = collaborators.storage().clone();
            let qbit = qbit_flagging_push(Arc::new(AtomicBool::new(false))).await;
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
            cider_test_support::fault::fail_inserts(&storage, "episode_history").await;

            let grabbed = manual_grab(
                &collaborators,
                series_id,
                "X-Men.97.S02E01.1080p.WEB-DL.x264-FLUX",
            )
            .await;

            assert!(
                matches!(grabbed, Err(ImportError::Storage(_))),
                "a grab whose episode coverage was not written fails: {grabbed:?}",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_manual_grab_of_a_title_naming_no_season_records_a_whole_series_grab() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, false).await;
            let storage = collaborators.storage().clone();
            let qbit = qbit_flagging_push(Arc::new(AtomicBool::new(false))).await;
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

            let handle = manual_grab(&collaborators, series_id, "X-Men.97.1080p.WEB-DL.x264-FLUX")
                .await
                .expect("grab")
                .expect("the series exists");

            let grab = storage
                .grab_history()
                .by_external_id(&handle)
                .await
                .expect("grab lookup")
                .expect("the grab is recorded");
            assert_eq!(
                Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                grab.media_target,
                "the grab names the series",
            );
            assert!(
                storage
                    .episode_history()
                    .by_series(series_id)
                    .await
                    .expect("history")
                    .is_empty(),
                "a whole-series grab covers no episode",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_manual_grab_of_a_season_the_library_lacks_covers_nothing() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, false).await;
            let storage = collaborators.storage().clone();
            let qbit = qbit_flagging_push(Arc::new(AtomicBool::new(false))).await;
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

            let handle = manual_grab(
                &collaborators,
                series_id,
                "X-Men.97.S09E01.1080p.WEB-DL.x264-FLUX",
            )
            .await
            .expect("grab");

            assert_eq!(
                Some("deadbeef".to_owned()),
                handle,
                "the grab answers its handle"
            );
            assert!(
                storage
                    .episode_history()
                    .by_series(series_id)
                    .await
                    .expect("history")
                    .is_empty(),
                "an episode of a season the library lacks covers nothing",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_manual_grab_publishes_the_episodes_it_covers_once() {
            let indexer = MockServer::start().await;
            let (seeded, series_id, _dir) = seed(&indexer, false).await;
            let storage = seeded.storage().clone();
            let season_id = storage
                .seasons()
                .by_series(series_id)
                .await
                .expect("seasons")[0]
                .id;
            for number in [3, 2] {
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id,
                        season_id,
                        number,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(Timestamp::now()),
                        monitored: false,
                    })
                    .await
                    .expect("episode");
            }
            let grabs = [
                ("e0e0e0e0", "X-Men.97.S02E02.1080p.WEB-DL.x264-FLUX"),
                ("facefeed", "X-Men.97.S02.1080p.WEB-DL.x264-FLUX"),
                ("beadbead", "X-Men.97.1080p.WEB-DL.x264-FLUX"),
            ];
            let qbit = qbit_listing_each_push(grabs.map(|(hash, _title)| hash)).await;
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
            let hook = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&hook)
                .await;
            let subscriber = Subscriber::new(
                "ops",
                SafeWebhookUrl::from_url_trusted(
                    Url::parse(&format!("{}/hook", hook.uri())).expect("the hook url parses"),
                ),
                None,
                vec!["cider.media.*".to_owned()],
            );
            let (bus, dispatcher) = EventBus::start(BusConfig::default(), vec![subscriber])
                .expect("the webhook bus starts");
            let collaborators = TvCollaborators::from_parts(
                storage.clone(),
                Arc::new(FakeSeriesMetadataProvider::new()),
                Arc::new(bus),
                dialling_cache(),
            );

            for (hash, title) in grabs {
                collaborators
                    .grab(
                        series_id,
                        None,
                        &GrabRelease {
                            release_id: hash.to_owned(),
                            title: title.to_owned(),
                            download_url: format!("magnet:?xt=urn:btih:{hash}"),
                            indexer: None,
                        },
                        Timestamp::now(),
                    )
                    .await
                    .expect("grab")
                    .expect("the series exists");
            }
            drop(collaborators);
            dispatcher.await.expect("the bus delivers its events");

            let published: Vec<(serde_json::Value, serde_json::Value)> = hook
                .received_requests()
                .await
                .expect("recording")
                .iter()
                .map(|request| {
                    let event: serde_json::Value =
                        serde_json::from_slice(&request.body).expect("a CloudEvent body");
                    (event["type"].clone(), event["data"]["episodes"].clone())
                })
                .collect();
            assert_eq!(
                vec![
                    (
                        serde_json::json!("cider.media.grabbed.v1"),
                        serde_json::json!([2])
                    ),
                    (
                        serde_json::json!("cider.media.grabbed.v1"),
                        serde_json::json!([1, 2, 3])
                    ),
                ],
                published,
                "an episode grab and a season pack each publish their episodes, sorted; \
                 a title naming no season publishes nothing",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_failed_picker_grab_of_a_span_release_writes_no_failed_rows() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            let storage = collaborators.storage().clone();
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number: 3,
                    monitored: true,
                })
                .await
                .expect("season 3");
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id,
                    season_id: season.id,
                    number: 1,
                    absolute_number: None,
                    title: None,
                    aired_at: Some(Timestamp::now()),
                    monitored: true,
                })
                .await
                .expect("season 3 episode");

            let grabbed = collaborators
                .grab(
                    series_id,
                    None,
                    &GrabRelease {
                        release_id: "span-release".to_owned(),
                        title: "X-Men.97.S02-S03.1080p.WEB-DL.x264-FLUX".to_owned(),
                        download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                        indexer: None,
                    },
                    Timestamp::now(),
                )
                .await;

            let mut failed = Vec::new();
            for episode in storage
                .episodes()
                .by_series(series_id)
                .await
                .expect("episodes")
            {
                failed.push(
                    storage
                        .episode_history()
                        .by_episode(episode.id)
                        .await
                        .expect("history")
                        .iter()
                        .filter(|row| row.kind == EpisodeHistoryKind::Failed)
                        .count(),
                );
            }
            assert!(
                grabbed.is_err(),
                "no download client is configured, so the picker grab fails"
            );
            assert_eq!(
                vec![0, 0],
                failed,
                "a picker grab that fails writes no Failed row, span or not",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_picked_span_release_selects_every_episode_of_its_seasons() {
            const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
            const SPAN_TITLE: &str = "X-Men.97.S02-S03.1080p.WEB-DL.x264-FLUX";
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            let storage = collaborators.storage().clone();
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number: 3,
                    monitored: false,
                })
                .await
                .expect("season 3");
            for number in [1, 2] {
                storage
                    .episodes()
                    .create(&NewEpisode {
                        series_id,
                        season_id: season.id,
                        number,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(Timestamp::now()),
                        monitored: false,
                    })
                    .await
                    .expect("an unmonitored season 3 episode");
            }
            let files = [
                "X-Men.97.S01E01.1080p.WEB-DL.mkv",
                "X-Men.97.S02E01.1080p.WEB-DL.mkv",
                "X-Men.97.S03E01.1080p.WEB-DL.mkv",
                "X-Men.97.S03E02.1080p.WEB-DL.mkv",
                "X-Men.97.S04E01.1080p.WEB-DL.mkv",
            ];
            Mock::given(method("GET"))
                .and(path("/dl/span.torrent"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_bytes(crate::tv::test::pack_torrent(SPAN_TITLE, &files)),
                )
                .mount(&indexer)
                .await;
            let qbit = qbit_selecting_files(HASH, SPAN_TITLE, &files).await;
            seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;

            collaborators
                .grab(
                    series_id,
                    None,
                    &GrabRelease {
                        release_id: "span".to_owned(),
                        title: SPAN_TITLE.to_owned(),
                        download_url: format!("{}/dl/span.torrent", indexer.uri()),
                        indexer: None,
                    },
                    Timestamp::now(),
                )
                .await
                .expect("the picked span is grabbed")
                .expect("the series exists");

            let selections: Vec<String> = qbit
                .received_requests()
                .await
                .expect("recording")
                .iter()
                .filter(|request| request.url.path() == "/api/v2/torrents/filePrio")
                .map(|request| String::from_utf8_lossy(&request.body).into_owned())
                .collect();
            assert_eq!(
                vec![format!("hash={HASH}&id=0%7C4&priority=0")],
                selections,
                "every episode of seasons 2 and 3 downloads, monitored or not; another season's files are skipped",
            );
            storage.close().await;
        }

        async fn qbit_selecting_files(hash: &str, name: &str, files: &[&str]) -> MockServer {
            let server = MockServer::start().await;
            let added = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&added);
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/add"))
                .respond_with(move |_req: &Request| {
                    flag.store(true, Ordering::SeqCst);
                    ResponseTemplate::new(200).set_body_string("Ok.")
                })
                .mount(&server)
                .await;
            let listed = serde_json::json!([{
                "hash": hash, "name": name, "category": "cider",
                "progress": 0.0_f32, "state": "stoppedDL", "size": 1000_u64,
                "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64,
                "save_path": "/dl", "content_path": format!("/dl/{name}")
            }]);
            Mock::given(method("GET"))
                .and(path("/api/v2/torrents/info"))
                .respond_with(move |_req: &Request| {
                    let torrents = if added.load(Ordering::SeqCst) {
                        listed.clone()
                    } else {
                        serde_json::json!([])
                    };
                    ResponseTemplate::new(200).set_body_json(torrents)
                })
                .mount(&server)
                .await;
            let listing: Vec<serde_json::Value> = files
                .iter()
                .map(|file| serde_json::json!({ "name": format!("{name}/{file}") }))
                .collect();
            Mock::given(method("GET"))
                .and(path("/api/v2/torrents/files"))
                .respond_with(ResponseTemplate::new(200).set_body_json(listing))
                .mount(&server)
                .await;
            for (endpoint, field) in [
                ("/api/v2/torrents/filePrio", "hash="),
                ("/api/v2/torrents/start", "hashes="),
            ] {
                Mock::given(method("POST"))
                    .and(path(endpoint))
                    .and(body_string_contains(field))
                    .respond_with(ResponseTemplate::new(200))
                    .mount(&server)
                    .await;
            }
            server
        }

        const ROUTED_EPISODE_TITLE: &str = "X-Men.97.S02E01.1080p.WEB-DL.x264-FLUX";

        #[tokio::test]
        async fn search_missing_routes_each_grab_by_capability() {
            let indexer = cider_test_support::mocks::tv_newznab_mock(
                ROUTED_EPISODE_TITLE,
                "magnet:?xt=urn:btih:fightclubdeadbeef",
            )
            .await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            seed_client(
                collaborators.storage(),
                DownloadClientKind::Soulseek,
                SOULSEEK_URL,
            )
            .await;
            let qbit =
                cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_EPISODE_TITLE, "/dl")
                    .await;
            let qbit_id = seed_client(
                collaborators.storage(),
                DownloadClientKind::Qbittorrent,
                &qbit.uri(),
            )
            .await;

            let summary = collaborators
                .search_missing(series_id, Timestamp::now())
                .await
                .expect("search-missing runs")
                .expect("the series exists");

            assert_eq!(
                SearchMissingSummary {
                    considered: 1,
                    grabbed: 1,
                    ..SearchMissingSummary::default()
                },
                summary,
                "the episode was grabbed",
            );
            assert_eq!(
                vec![qbit_id],
                recorded_clients(collaborators.storage()).await,
                "the grab went past the lower-id Soulseek client",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn a_release_list_grab_is_recorded_as_picked_and_a_search_missing_grab_is_not() {
            const MAGNET: &str = "magnet:?xt=urn:btih:xmendeadbeef";
            let release = GrabRelease {
                release_id: "rid".to_owned(),
                title: ROUTED_EPISODE_TITLE.to_owned(),
                download_url: MAGNET.to_owned(),
                indexer: None,
            };
            let mut chosen = Vec::new();
            for list in ["series", "episode", "none"] {
                let indexer =
                    cider_test_support::mocks::tv_newznab_mock(ROUTED_EPISODE_TITLE, MAGNET).await;
                let (collaborators, series_id, _dir) = seed(&indexer, true).await;
                let qbit = cider_test_support::mocks::qbittorrent_mock(
                    "cider",
                    ROUTED_EPISODE_TITLE,
                    "/dl",
                )
                .await;
                seed_client(
                    collaborators.storage(),
                    DownloadClientKind::Qbittorrent,
                    &qbit.uri(),
                )
                .await;

                let episode_id = first_episode(collaborators.storage(), series_id).await;
                if list == "none" {
                    collaborators
                        .search_missing(series_id, Timestamp::now())
                        .await
                        .expect("search-missing runs");
                } else {
                    let of_the_episode = (list == "episode").then_some(episode_id);
                    collaborators
                        .grab(series_id, of_the_episode, &release, Timestamp::now())
                        .await
                        .expect("the pick is grabbed");
                }

                chosen.extend(
                    collaborators
                        .storage()
                        .grab_history()
                        .list()
                        .await
                        .expect("the grabs read")
                        .into_iter()
                        .map(|grab| match grab.by {
                            GrabbedBy::Operator { episode_id: named } => {
                                Some(named == Some(episode_id))
                            }
                            GrabbedBy::Cider => None,
                        }),
                );
                collaborators.storage().close().await;
            }

            assert_eq!(
                vec![Some(false), Some(true), None],
                chosen,
                "a pick is the operator's and names the episode whose release list it came from, \
                 a grab cider's search made is not",
            );
        }

        async fn first_episode(storage: &Storage, series_id: i64) -> i64 {
            storage
                .episodes()
                .by_series(series_id)
                .await
                .expect("the episodes read")
                .first()
                .expect("the series has an episode")
                .id
        }

        #[tokio::test]
        async fn a_pick_for_an_episode_of_another_series_is_a_bad_reference_and_grabs_nothing() {
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            let storage = collaborators.storage();
            let other = storage
                .series()
                .create(&test_util::new_series(
                    79_126,
                    "The Wire",
                    test_util::Placement::on_seeded_profile(storage, MediaType::Tv, "/data/other")
                        .await,
                ))
                .await
                .expect("the other series");
            let release = GrabRelease {
                release_id: "rid".to_owned(),
                title: ROUTED_EPISODE_TITLE.to_owned(),
                download_url: "magnet:?xt=urn:btih:xmendeadbeef".to_owned(),
                indexer: None,
            };

            let refused = [
                collaborators
                    .grab(
                        other.id,
                        Some(first_episode(storage, series_id).await),
                        &release,
                        Timestamp::now(),
                    )
                    .await,
                collaborators
                    .grab(series_id, Some(i64::MAX), &release, Timestamp::now())
                    .await,
            ];

            assert!(
                refused.iter().all(|answer| matches!(
                    answer,
                    Err(ImportError::InvalidReference {
                        kind: "episode",
                        ..
                    })
                )),
                "neither another series' episode nor one that is gone is picked: {refused:?}",
            );
            assert!(
                storage
                    .grab_history()
                    .list()
                    .await
                    .expect("the grabs read")
                    .is_empty(),
                "a refused pick records no grab",
            );
        }

        // A manual series grab no enabled download client can take answers the
        // one 400 every grab route gives, never a 502 download failure.
        #[tokio::test]
        async fn a_series_grab_no_enabled_client_accepts_is_no_capable_client() {
            const MAGNET: &str = "magnet:?xt=urn:btih:xmendeadbeef";
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            seed_client(
                collaborators.storage(),
                DownloadClientKind::Soulseek,
                SOULSEEK_URL,
            )
            .await;
            let release = GrabRelease {
                release_id: "rid".to_owned(),
                title: ROUTED_EPISODE_TITLE.to_owned(),
                download_url: MAGNET.to_owned(),
                indexer: None,
            };

            let err = collaborators
                .grab(series_id, None, &release, Timestamp::now())
                .await
                .expect_err("no enabled client accepts a magnet");

            let expected = cider_search::unserviceable_release_message(
                &cider_search::parse_release_url(MAGNET).expect("a magnet"),
            );
            assert!(
                matches!(&err, ImportError::NoCapableClient { detail } if *detail == expected),
                "the series grab names the client a magnet needs, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn a_copy_already_downloading_for_its_series_is_refused() {
            const MAGNET: &str = "magnet:?xt=urn:btih:xmendeadbeef";
            let indexer = MockServer::start().await;
            let (collaborators, series_id, _dir) = seed(&indexer, true).await;
            let qbit =
                cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_EPISODE_TITLE, "/dl")
                    .await;
            let qbit_id = seed_client(
                collaborators.storage(),
                DownloadClientKind::Qbittorrent,
                &qbit.uri(),
            )
            .await;
            collaborators
                .storage()
                .grab_history()
                .insert(&NewGrab {
                    release_id: "rid".to_owned(),
                    title: ROUTED_EPISODE_TITLE.to_owned(),
                    indexer: None,
                    download_client: qbit_id,
                    external_id: Some("open".to_owned()),
                    target: None,
                    media_target: Some(GrabTarget {
                        kind: GrabTargetKind::Series,
                        id: series_id,
                    }),
                    by: GrabbedBy::Cider,
                    status: GrabStatus::Grabbed,
                    grabbed_at: 1,
                })
                .await
                .expect("an open grab of the copy");
            let release = GrabRelease {
                release_id: "rid".to_owned(),
                title: ROUTED_EPISODE_TITLE.to_owned(),
                download_url: MAGNET.to_owned(),
                indexer: None,
            };

            let err = collaborators
                .grab(series_id, None, &release, Timestamp::now())
                .await
                .expect_err("the copy is already downloading for the series");

            assert!(
                matches!(err, ImportError::AlreadyDownloading),
                "the grab is refused as already downloading, got {err:?}",
            );
            assert_eq!(
                (0, vec![qbit_id]),
                (
                    qbit_adds(&qbit).await,
                    recorded_clients(collaborators.storage()).await
                ),
                "nothing is pushed and no second grab row is recorded",
            );
            collaborators.storage().close().await;
        }

        #[tokio::test]
        async fn tv_search_missing_rejects_an_egress_blocked_client() {
            let indexer = MockServer::start().await;
            let (seeded, series_id, _dir) = seed(&indexer, true).await;
            let collaborators = fail_closed(&seeded);
            seed_client(
                collaborators.storage(),
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            )
            .await;

            let err = collaborators
                .search_missing(series_id, Timestamp::now())
                .await
                .expect_err("nothing is left to route to");

            assert!(
                matches!(&err, ImportError::EgressBlocked { detail }
                    if detail.starts_with("download-client url")),
                "the verb rejects with the egress guard's wording, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        // A permitted Soulseek client takes no episode release, so a blocked
        // qBittorrent beside it leaves the verb nowhere to send one.
        #[tokio::test]
        async fn tv_search_missing_rejects_when_no_permitted_client_takes_an_episode_release() {
            let indexer = MockServer::start().await;
            let (seeded, series_id, _dir) = seed(&indexer, true).await;
            let collaborators = fail_closed(&seeded);
            seed_client(
                collaborators.storage(),
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
            )
            .await;
            seed_client(
                collaborators.storage(),
                DownloadClientKind::Soulseek,
                "https://slskd.example",
            )
            .await;

            let err = collaborators
                .search_missing(series_id, Timestamp::now())
                .await
                .expect_err("no permitted client takes an episode release");

            assert!(
                matches!(&err, ImportError::EgressBlocked { detail }
                    if detail.starts_with("download-client url")),
                "the verb rejects with the blocked qBittorrent's refusal, got {err:?}",
            );
            collaborators.storage().close().await;
        }

        fn fail_closed(collaborators: &TvCollaborators) -> TvCollaborators {
            let (event_bus, _dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            TvCollaborators::from_parts(
                collaborators.storage().clone(),
                Arc::new(FakeSeriesMetadataProvider::new()),
                Arc::new(event_bus),
                AdapterCache::default(),
            )
        }

        // A qBittorrent mock listing the newest push's torrent first, where the
        // push looks for its own, by the `hashes` in push order.
        async fn qbit_listing_each_push(hashes: [&'static str; 3]) -> MockServer {
            let server = MockServer::start().await;
            let pushes = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&pushes);
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/add"))
                .respond_with(move |_req: &Request| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    ResponseTemplate::new(200).set_body_string("Ok.")
                })
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/v2/torrents/info"))
                .respond_with(move |_req: &Request| {
                    let listed: Vec<serde_json::Value> = hashes
                        .iter()
                        .take(pushes.load(Ordering::SeqCst))
                        .rev()
                        .map(|hash| {
                            serde_json::json!({
                                "hash": hash, "name": hash, "category": "cider",
                                "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
                                "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64,
                                "save_path": "/dl", "content_path": format!("/dl/{hash}")
                            })
                        })
                        .collect();
                    ResponseTemplate::new(200).set_body_json(listed)
                })
                .mount(&server)
                .await;
            server
        }

        async fn qbit_flagging_push(pushed: Arc<AtomicBool>) -> MockServer {
            let server = MockServer::start().await;
            let listed = Arc::clone(&pushed);
            Mock::given(method("GET"))
                .and(path("/api/v2/torrents/info"))
                .respond_with(move |_req: &Request| {
                    let torrents = if listed.load(Ordering::SeqCst) {
                        serde_json::json!([{
                            "hash": "deadbeef", "name": "New", "category": "tv",
                            "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
                            "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64,
                            "save_path": "/dl", "content_path": "/dl/New"
                        }])
                    } else {
                        serde_json::json!([])
                    };
                    ResponseTemplate::new(200).set_body_json(torrents)
                })
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/api/v2/torrents/add"))
                .respond_with(move |_req: &Request| {
                    pushed.store(true, Ordering::SeqCst);
                    ResponseTemplate::new(200).set_body_string("Ok.")
                })
                .mount(&server)
                .await;
            server
        }
    }

    mod title_writes {
        #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
        use jiff::Timestamp;

        use super::{dialling_cache, tv_profile};

        use std::sync::Arc;

        use tempfile::TempDir;

        use cider_api::series_routes::port::SeriesLibrary;
        use cider_core::{MediaType, QualityTier, SeriesStatus};
        use cider_events::{BusConfig, EventBus};
        use cider_storage::test_util::{self, Placement, TestStorage, storage};
        use cider_storage::{
            NewEpisode, NewQualityProfile, NewRootFolder, NewSeason, NewSeasonWithEpisodes,
            NewSeries, Storage,
        };
        use cider_test_support::fake_series_metadata::FakeSeriesMetadataProvider;

        use crate::tv::TvCollaborators;

        struct Seeded {
            collaborators: TvCollaborators,
            series_id: i64,
            episode_ids: Vec<i64>,
            library: TempDir,
            _db: TempDir,
        }

        async fn seed(episodes: u16, monitored: bool) -> Seeded {
            let TestStorage { storage, dir: db } = storage().await;
            let library = TempDir::new().expect("library dir");
            let now = Timestamp::now();
            let root = storage
                .root_folders()
                .create(&NewRootFolder {
                    path: library.path().to_string_lossy().into_owned(),
                    media_type: MediaType::Tv,
                    created_at: now,
                })
                .await
                .expect("root");
            let profile = storage
                .quality_profiles()
                .create(&NewQualityProfile {
                    profile: tv_profile(),
                    created_at: now,
                })
                .await
                .expect("profile");
            let placement = Placement {
                root_folder_id: root.id,
                quality_profile_id: profile.id,
            };
            let series = storage
                .series()
                .create_with_children(
                    &NewSeries {
                        year: Some(2008),
                        status: SeriesStatus::Ended,
                        added_at: now,
                        ..test_util::new_series(81_189, "Breaking Bad", placement)
                    },
                    &[NewSeasonWithEpisodes {
                        season: NewSeason {
                            series_id: 0,
                            number: 1,
                            monitored,
                        },
                        episodes: (1..=episodes)
                            .map(|number| NewEpisode {
                                series_id: 0,
                                season_id: 0,
                                number,
                                absolute_number: Some(number),
                                title: None,
                                aired_at: None,
                                monitored,
                            })
                            .collect(),
                    }],
                )
                .await
                .expect("seed series");
            let episode_ids = storage
                .episodes()
                .by_series(series.id)
                .await
                .expect("episodes")
                .into_iter()
                .map(|episode| episode.id)
                .collect();
            let (event_bus, _dispatcher) =
                EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
            let collaborators = TvCollaborators::from_parts(
                storage,
                Arc::new(FakeSeriesMetadataProvider::new()),
                Arc::new(event_bus),
                dialling_cache(),
            );
            Seeded {
                collaborators,
                series_id: series.id,
                episode_ids,
                library,
                _db: db,
            }
        }

        async fn record_file(storage: &Storage, episode_ids: &[i64], path: &std::path::Path) {
            let file = storage
                .episode_files()
                .create(&cider_storage::test_util::episode_file(
                    path.to_string_lossy().into_owned(),
                    13,
                    Some(QualityTier::WebDl1080p),
                    None,
                    Timestamp::now(),
                ))
                .await
                .expect("file row");
            storage
                .episode_files()
                .attach(file.id, episode_ids)
                .await
                .expect("attach");
        }

        async fn series_row(storage: &Storage, series_id: i64) -> Option<i64> {
            storage
                .series()
                .by_id(series_id)
                .await
                .expect("series read")
                .map(|series| series.id)
        }

        // The one episode of a second series under the seeded series' root.
        async fn other_series_episode(storage: &Storage, seeded: &Seeded) -> i64 {
            let first = storage
                .series()
                .by_id(seeded.series_id)
                .await
                .expect("series read")
                .expect("seeded series");
            let other = storage
                .series()
                .create_with_children(
                    &NewSeries {
                        year: Some(2005),
                        status: SeriesStatus::Ended,
                        added_at: Timestamp::now(),
                        ..test_util::new_series(
                            73_244,
                            "The Office",
                            Placement {
                                root_folder_id: first.root_folder_id,
                                quality_profile_id: first.quality_profile_id,
                            },
                        )
                    },
                    &[NewSeasonWithEpisodes {
                        season: NewSeason {
                            series_id: 0,
                            number: 1,
                            monitored: true,
                        },
                        episodes: vec![NewEpisode {
                            series_id: 0,
                            season_id: 0,
                            number: 1,
                            absolute_number: Some(1),
                            title: None,
                            aired_at: None,
                            monitored: true,
                        }],
                    }],
                )
                .await
                .expect("second series");
            storage
                .episodes()
                .by_series(other.id)
                .await
                .expect("episodes")
                .first()
                .expect("its episode")
                .id
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_removes_them_from_disk() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let season_dir = seeded.library.path().join("Breaking Bad").join("Season 01");
            std::fs::create_dir_all(&season_dir).expect("season dir");
            let on_disk = season_dir.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&on_disk, b"episode bytes").expect("episode file");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;

            seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .expect("delete");

            assert_eq!(
                (false, None),
                (
                    on_disk.exists(),
                    series_row(&storage, seeded.series_id).await
                ),
                "a series deleted with \"Also delete files\" leaves no episode file and no row behind",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_removes_its_emptied_season_and_series_folders() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let series_dir = seeded.library.path().join("Breaking Bad");
            let season_dir = series_dir.join("Season 01");
            std::fs::create_dir_all(&season_dir).expect("season dir");
            let on_disk = season_dir.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&on_disk, b"episode bytes").expect("episode file");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;

            seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .expect("delete");

            assert_eq!(
                (false, true),
                (series_dir.exists(), seeded.library.path().is_dir()),
                "the season and series folders the delete emptied go, and the tv root stays",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_keeps_its_folder_while_a_plexmatch_holds_it() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let series_dir = seeded.library.path().join("Breaking Bad");
            let season_dir = series_dir.join("Season 01");
            std::fs::create_dir_all(&season_dir).expect("season dir");
            let plexmatch = series_dir.join(".plexmatch");
            std::fs::write(&plexmatch, b"tvdbid: 81189").expect("plexmatch");
            let on_disk = season_dir.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&on_disk, b"episode bytes").expect("episode file");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;

            seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .expect("delete");

            assert_eq!(
                (false, true),
                (season_dir.exists(), plexmatch.is_file()),
                "the emptied season folder goes; the series folder stays with its .plexmatch",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_removes_one_recorded_under_another_tv_root() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let second = TempDir::new().expect("second tv root");
            storage
                .root_folders()
                .create(&NewRootFolder {
                    path: second.path().to_string_lossy().into_owned(),
                    media_type: MediaType::Tv,
                    created_at: Timestamp::now(),
                })
                .await
                .expect("second tv root");
            let season_dir = second.path().join("Breaking Bad").join("Season 01");
            std::fs::create_dir_all(&season_dir).expect("season dir");
            let on_disk = season_dir.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&on_disk, b"episode bytes").expect("episode file");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;

            seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .expect("delete");

            assert_eq!(
                (false, None),
                (
                    on_disk.exists(),
                    series_row(&storage, seeded.series_id).await
                ),
                "a file the library records for the series under another tv root is removed with it",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_without_its_files_leaves_them_on_disk() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let on_disk = seeded
                .library
                .path()
                .join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&on_disk, b"episode bytes").expect("episode file");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;

            seeded
                .collaborators
                .delete(seeded.series_id, false)
                .await
                .expect("delete");

            assert_eq!(
                (true, None),
                (
                    on_disk.exists(),
                    series_row(&storage, seeded.series_id).await
                ),
                "a delete without \"Also delete files\" removes the rows only",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_removes_none_while_one_lies_outside_every_tv_root()
         {
            let seeded = seed(2, true).await;
            let storage = seeded.collaborators.storage().clone();
            let inside = seeded
                .library
                .path()
                .join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&inside, b"episode bytes").expect("inside file");
            let outside = TempDir::new().expect("outside dir");
            let elsewhere = outside.path().join("Breaking.Bad.S01E02.1080p.WEB-DL.mkv");
            std::fs::write(&elsewhere, b"episode bytes").expect("outside file");
            record_file(&storage, &seeded.episode_ids[..1], &inside).await;
            record_file(&storage, &seeded.episode_ids[1..], &elsewhere).await;

            let refused = seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .is_err();

            assert_eq!(
                (true, true, true),
                (refused, inside.exists(), elsewhere.exists()),
                "one file outside every tv root refuses the whole delete before any file goes",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_refuses_a_file_outside_every_tv_root() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let outside = TempDir::new().expect("outside dir");
            let elsewhere = outside.path().join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&elsewhere, b"episode bytes").expect("outside file");
            record_file(&storage, &seeded.episode_ids, &elsewhere).await;

            let refused = seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .is_err();

            assert_eq!(
                (true, true, Some(seeded.series_id)),
                (
                    refused,
                    elsewhere.exists(),
                    series_row(&storage, seeded.series_id).await
                ),
                "a recorded file outside every tv root refuses the delete: the file and the rows stay",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_refuses_a_symlinked_folder_out_of_its_root() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let outside = TempDir::new().expect("outside dir");
            let target = outside.path().join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&target, b"episode bytes").expect("outside file");
            let link = seeded.library.path().join("Breaking Bad");
            std::os::unix::fs::symlink(outside.path(), &link).expect("symlinked folder");
            record_file(
                &storage,
                &seeded.episode_ids,
                &link.join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv"),
            )
            .await;

            let refused = seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .is_err();

            assert_eq!(
                (true, true),
                (refused, target.exists()),
                "a path leaving the root through a symlinked folder refuses the delete and is not deleted",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_is_refused_while_its_root_is_missing() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let on_disk = seeded
                .library
                .path()
                .join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            record_file(&storage, &seeded.episode_ids, &on_disk).await;
            let kept = TempDir::new().expect("kept dir");
            let elsewhere = kept.path().join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&elsewhere, b"episode bytes").expect("kept file");
            record_file(&storage, &seeded.episode_ids, &elsewhere).await;
            std::fs::remove_dir_all(seeded.library.path()).expect("unmount the root");

            let refused = seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .is_err();

            assert_eq!(
                (true, true, Some(seeded.series_id)),
                (
                    refused,
                    elsewhere.exists(),
                    series_row(&storage, seeded.series_id).await
                ),
                "with the only tv root unresolvable the delete is refused: no file goes and the rows stay",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn deleting_a_series_with_its_files_keeps_a_file_another_series_records() {
            let seeded = seed(1, true).await;
            let storage = seeded.collaborators.storage().clone();
            let shared = seeded
                .library
                .path()
                .join("Breaking.Bad.S01E01.1080p.WEB-DL.mkv");
            std::fs::write(&shared, b"episode bytes").expect("shared file");
            let other = other_series_episode(&storage, &seeded).await;
            let mut both = seeded.episode_ids.clone();
            both.push(other);
            record_file(&storage, &both, &shared).await;

            seeded
                .collaborators
                .delete(seeded.series_id, true)
                .await
                .expect("delete");

            assert!(
                shared.exists(),
                "a file that also backs another series' episode stays on disk",
            );
            storage.close().await;
        }

        #[tokio::test]
        async fn a_season_monitor_toggle_that_fails_partway_changes_nothing() {
            let seeded = seed(3, false).await;
            let storage = seeded.collaborators.storage().clone();
            cider_test_support::fault::fail_updates_matching(
                &storage,
                "episodes",
                "id",
                seeded.episode_ids[2],
            )
            .await;

            let toggled = seeded
                .collaborators
                .set_season_monitored(seeded.series_id, 1, true)
                .await;

            let season_monitored = storage
                .seasons()
                .by_series(seeded.series_id)
                .await
                .expect("seasons")
                .iter()
                .any(|season| season.monitored);
            let episodes_monitored: Vec<bool> = storage
                .episodes()
                .by_series(seeded.series_id)
                .await
                .expect("episodes")
                .iter()
                .map(|episode| episode.monitored)
                .collect();
            assert_eq!(
                (true, false, vec![false, false, false]),
                (toggled.is_err(), season_monitored, episodes_monitored),
                "a toggle that cannot write every episode leaves the season and its episodes as they were",
            );
            storage.close().await;
        }
    }
}
