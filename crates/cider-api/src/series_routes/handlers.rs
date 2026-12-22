//! `/api/series` + `/api/calendar` — the TV-library REST surface.
//!
//! Every handler drives the [`SeriesLibrary`] port (the composition root wires
//! its owned `TvCollaborators` behind it); the API never names the metadata /
//! download adapter crates. Orchestrator failures map to the wire via
//! [`map_import_error`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{
    GrabTargetKind, LibraryState, MediaType, MonitoredChild, NewSeasons, SeasonAirDates,
    SeasonStart, SeriesStatus, TmdbId, episode_state, rollup,
};
use cider_search::ReleaseSearchView;
use cider_storage::{ActivitySubjectKind, AliasWrite, SeriesMonitoredCounts, Storage};
use jiff::Timestamp;

use crate::acquisition_routes::episode;
use crate::calendar_routes::items;
use crate::calendar_routes::view::CalendarItemView;
use crate::config_routes::time::{self, parse_rfc3339};
use crate::file_delete::DeleteTitleParams;
use crate::grab;
use crate::library_ref;
use crate::library_state::{
    LibraryStateView, downloading_episode_ids, downloading_targets, in_flight_handles,
};
use crate::movie_routes::error::map_import_error;
use crate::search_missing;
use crate::series_routes::port::{
    SearchScope, SeasonWithCounts, SeriesDetail, SeriesLibrary, SeriesWithCounts,
};
use crate::ws::{EventHub, LibraryAction, LibraryChange};

use crate::series_routes::request::{
    AddSeriesRequest, CalendarParams, GrabSeriesRequest, SeriesListParams, SeriesLookupParams,
    SetMonitoredRequest, SetSeriesAliasesRequest, UpdateSeriesRequest,
};
use crate::series_routes::view::{
    EpisodeCopyView, EpisodeHistoryView, EpisodeRemovalView, EpisodeView, SeasonReads, SeasonView,
    SeriesCandidateView, SeriesCounts, SeriesDetailView, SeriesRefreshView, SeriesView, ToCome,
};

// Equivalent to `rollup`ing the series' monitored episodes, computed from the one aggregate pass instead of per-episode.
fn series_list_state(
    counts: Option<&SeriesMonitoredCounts>,
    is_downloading: bool,
) -> LibraryStateView {
    let state = if is_downloading {
        LibraryState::Downloading
    } else if counts.is_some_and(|c| c.aired_missing_count > 0) {
        LibraryState::Missing
    } else if counts.is_some_and(|c| c.future_monitored_count > 0) {
        LibraryState::Upcoming
    } else {
        LibraryState::Available
    };
    state.into()
}

/// The reason every series surface refuses while no series-metadata provider
/// is configured, naming the setting that enables it.
pub const SERIES_DISABLED: &str =
    "tv library disabled: set a TMDB API key in Settings → Media servers";

fn require(library: Option<Arc<dyn SeriesLibrary>>) -> Result<Arc<dyn SeriesLibrary>, CiderError> {
    library.ok_or(CiderError::Unavailable(SERIES_DISABLED))
}

/// The series grab routes' acknowledgement: the client-side handle id of the
/// enqueued release, when the client reported one.
///
/// Its schema is registered as `SeriesGrabAck` (via `#[schema(as = ...)]`) so it
/// does not collide with the movie / music `GrabAck` shapes in the OpenAPI
/// components map — the three are the same shape but distinct named components.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(as = SeriesGrabAck)]
pub struct GrabAck {
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id), or `null` when the client reported none.
    pub external_id: Option<String>,
}

// The recorded grab always targets the series; `episode_id` is the episode whose release list the operator grabbed from.
async fn grab_for_series(
    library: Option<Arc<dyn SeriesLibrary>>,
    series_id: i64,
    episode_id: Option<i64>,
    body: GrabSeriesRequest,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    let library = require(library)?;
    grab::validate_download_url(&body.download_url)?;
    let release = body.into_release();
    library
        .grab(series_id, episode_id, &release, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .map(|external_id| {
            (
                StatusCode::CREATED,
                Json(GrabAck {
                    external_id: Some(external_id),
                }),
            )
        })
        .ok_or(CiderError::NotFound)
}

/// `GET /api/series` — list tracked series, optionally filtered.
#[utoipa::path(
    get,
    path = "/api/series",
    tag = "series",
    params(SeriesListParams),
    responses(
        (status = 200, description = "Tracked series", body = [SeriesView]),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn list_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    params: AppQuery<SeriesListParams>,
) -> Result<Json<Vec<SeriesView>>, CiderError> {
    let params = params.into_inner();
    let library = require(library)?;
    let filter = cider_storage::SeriesFilter::from(params);
    let series = library.list(&filter).await.map_err(map_import_error)?;
    let handles = in_flight_handles(&storage, &clients, &hub).await;
    let downloading = downloading_targets(&storage, &handles).await?;
    series_views(
        &storage,
        series,
        &handles,
        &downloading,
        time::now_whole_second(),
    )
    .await
    .map(Json)
}

/// Each of `series` as the series list serves it, in their order; `handles`
/// holds the downloads in flight and `downloading` the targets they are for.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn series_views(
    storage: &Storage,
    series: Vec<SeriesWithCounts>,
    handles: &HashMap<String, f32>,
    downloading: &HashSet<(GrabTargetKind, i64)>,
    now: Timestamp,
) -> Result<Vec<SeriesView>, CiderError> {
    let ids: Vec<i64> = series.iter().map(|row| row.series.id).collect();
    let mut downloading_episodes = HashSet::new();
    for &series_id in &ids {
        if downloading.contains(&(GrabTargetKind::Series, series_id)) {
            downloading_episodes
                .extend(downloading_episode_ids(storage, handles, series_id).await?);
        }
    }
    let counts = storage
        .episodes()
        .monitored_counts_for_series(&ids, &downloading_episodes, now.as_second())
        .await?;
    Ok(series
        .into_iter()
        .map(|row| {
            let is_downloading = downloading.contains(&(GrabTargetKind::Series, row.series.id));
            let state = series_list_state(counts.get(&row.series.id), is_downloading);
            let missing_episodes = counts
                .get(&row.series.id)
                .map_or(0, |c| c.aired_missing_count);
            SeriesView::with_counts(
                row.series,
                SeriesCounts {
                    downloaded_episodes: row.downloaded_episodes,
                    total_episodes: row.total_episodes,
                    season_count: row.season_count,
                    missing_episodes,
                },
                ToCome {
                    next_airing: row.next_airing,
                    announced_season: row.announced_season,
                },
                state,
            )
        })
        .collect())
}

/// `GET /api/series/lookup` — search TMDB for series candidates to add.
#[utoipa::path(
    get,
    path = "/api/series/lookup",
    tag = "series",
    params(SeriesLookupParams),
    responses(
        (status = 200, description = "Metadata candidates", body = [SeriesCandidateView]),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    params: AppQuery<SeriesLookupParams>,
) -> Result<Json<Vec<SeriesCandidateView>>, CiderError> {
    let params = params.into_inner();
    let library = require(library)?;
    let candidates = library
        .lookup(&params.query, params.year)
        .await
        .map_err(map_import_error)?;
    let ids: Vec<TmdbId> = candidates
        .iter()
        .filter_map(|candidate| candidate.tmdb_id)
        .collect();
    let held = library_ref::series(&storage, &ids).await?;
    Ok(Json(
        candidates
            .into_iter()
            .map(|candidate| {
                let library = candidate.tmdb_id.and_then(|id| held.get(&id).copied());
                SeriesCandidateView::new(candidate, library)
            })
            .collect(),
    ))
}

/// `GET /api/series/{id}` — fetch one series' full detail.
#[utoipa::path(
    get,
    path = "/api/series/{id}",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "Series detail", body = SeriesDetailView),
        (status = 404, description = "No such series"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn get_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<SeriesDetailView>, CiderError> {
    let library = require(library)?;
    let Some(detail) = library.detail(id).await.map_err(map_import_error)? else {
        return Err(CiderError::NotFound);
    };
    // Per-episode own-row states → per-season and series-wide rollups (over
    // monitored episodes), with the in-flight-grab overlay per episode.
    let episodes = storage.episodes().by_series_with_file_presence(id).await?;
    let handles = in_flight_handles(&storage, &clients, &hub).await;
    let downloading = downloading_episode_ids(&storage, &handles, id).await?;
    let now = time::now_whole_second();
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let mut season_children: HashMap<i64, Vec<MonitoredChild>> = HashMap::new();
    let mut series_children: Vec<MonitoredChild> = Vec::with_capacity(episodes.len());
    for row in &episodes {
        let episode = &row.episode;
        let airing = air_dates.airing(episode.season_id, episode.aired_at);
        let state = episode_state(row.has_file, downloading.contains(&episode.id), airing, now);
        let child = MonitoredChild {
            state,
            monitored: episode.monitored,
        };
        season_children
            .entry(episode.season_id)
            .or_default()
            .push(child);
        series_children.push(child);
    }
    let missing_episodes = storage
        .episodes()
        .monitored_counts_for_series(&[id], &downloading, now.as_second())
        .await?
        .get(&id)
        .map_or(0, |counts| counts.aired_missing_count);
    let to_come = storage
        .episodes()
        .list_facets_for_series(&[id], now.as_second())
        .await?
        .get(&id)
        .map_or_else(ToCome::default, |facets| ToCome {
            next_airing: facets.next_airing,
            announced_season: facets.announced_season,
        });
    let empty_cycles = storage.seasons().empty_search_cycles(id).await?;
    let pack_fallbacks: HashSet<i64> = season_children
        .iter()
        .filter(|(season_id, children)| {
            cider_core::takes_pack_fallback(
                empty_cycles.get(*season_id).copied().unwrap_or_default(),
                children
                    .iter()
                    .filter(|child| child.monitored)
                    .map(|child| child.state),
            )
        })
        .map(|(season_id, _)| *season_id)
        .collect();
    let states: HashMap<i64, LibraryStateView> = season_children
        .into_iter()
        .map(|(season_id, children)| (season_id, rollup(children).into()))
        .collect();
    let series_state: LibraryStateView = rollup(series_children).into();
    let unmonitored_seasons: Vec<i64> = detail
        .seasons
        .iter()
        .filter(|season| !season.season.monitored)
        .map(|season| season.season.id)
        .collect();
    let best_quality_reached = storage
        .cutoff()
        .best_quality_reached(ActivitySubjectKind::Season, &unmonitored_seasons)
        .await?;
    let new_seasons = new_seasons_of(&detail, &air_dates, now);
    Ok(Json(SeriesDetailView::assemble(
        detail,
        series_state,
        missing_episodes,
        to_come,
        new_seasons,
        &SeasonReads {
            states,
            best_quality_reached,
            pack_fallbacks,
        },
    )))
}

fn new_seasons_of(
    detail: &SeriesDetail,
    air_dates: &SeasonAirDates,
    now: Timestamp,
) -> Option<NewSeasons> {
    (!matches!(detail.series.status, SeriesStatus::Ended)).then(|| {
        NewSeasons::of(
            detail.monitors_new_seasons,
            detail
                .seasons
                .iter()
                .map(|SeasonWithCounts { season, .. }| SeasonStart {
                    number: season.number,
                    monitored: season.monitored,
                    started: air_dates.airing(season.id, None).has_aired(now),
                }),
        )
    })
}

/// `POST /api/series` — add a series by its TMDB id, then search it for missing
/// on a task of its own, which the answer does not wait for.
#[utoipa::path(
    post,
    path = "/api/series",
    tag = "series",
    request_body = AddSeriesRequest,
    responses(
        (status = 201, description = "Added series", body = SeriesView),
        (status = 400, description = "Invalid id or placement"),
        (status = 409, description = "Series already tracked"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn add_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(hub): State<EventHub>,
    body: AppJson<AddSeriesRequest>,
) -> Result<(StatusCode, Json<SeriesView>), CiderError> {
    let library = require(library)?;
    let request = body.into_inner().into_domain()?;
    let now = time::now_whole_second();
    let series = library.add(&request, now).await.map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Tv,
        LibraryAction::Added,
        series.id,
    ));
    let id = series.id;
    search_missing::start_after_add(MediaType::Tv, id, async move {
        library.search_missing(id, now).await
    });
    Ok((StatusCode::CREATED, Json(SeriesView::from(series))))
}

/// `POST /api/series/{id}/refresh` — re-fetch the series' metadata.
///
/// Overwrites the metadata columns, reconciles any new seasons / episodes into
/// the library, and returns the refreshed series with the counts of
/// newly-inserted rows.
#[utoipa::path(
    post,
    path = "/api/series/{id}/refresh",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "Refreshed series with new-row counts", body = SeriesRefreshView),
        (status = 404, description = "No such series"),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn refresh_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<SeriesRefreshView>, CiderError> {
    let refresh = require(library)?
        .refresh_series(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    Ok(Json(SeriesRefreshView::from(refresh)))
}

/// `PATCH /api/series/{id}` — partial update of a series' monitoring and
/// editable placement.
#[utoipa::path(
    patch,
    path = "/api/series/{id}",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    request_body = UpdateSeriesRequest,
    responses(
        (status = 200, description = "Updated series", body = SeriesView),
        (status = 400, description = "Invalid reference"),
        (status = 404, description = "No such series"),
        (status = 502, description = "Metadata provider failure while turning new seasons on; nothing changed"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn update_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
    body: AppJson<UpdateSeriesRequest>,
) -> Result<Json<SeriesView>, CiderError> {
    let library = require(library)?;
    let patch = body.into_inner().into();
    library
        .update(id, &patch)
        .await
        .map_err(map_import_error)?
        .map(|series| Json(SeriesView::from(series)))
        .ok_or(CiderError::NotFound)
}

/// `PUT /api/series/{id}/aliases` — replace the series' extra release names; a
/// list naming one it did not hold searches the series for missing on a task of
/// its own, which the answer does not wait for.
#[utoipa::path(
    put,
    path = "/api/series/{id}/aliases",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    request_body = SetSeriesAliasesRequest,
    responses(
        (status = 200, description = "The series with its new release names", body = SeriesView),
        (status = 400, description = "A refused release name, or more than 16"),
        (status = 404, description = "No such series"),
        (status = 409, description = "A name repeated in the list, the series' own title, or one naming another series' releases; nothing stored"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn set_series_aliases(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
    body: AppJson<SetSeriesAliasesRequest>,
) -> Result<Json<SeriesView>, CiderError> {
    let library = require(library)?;
    let aliases = body.into_inner().into_domain()?;
    match library
        .set_aliases(id, &aliases)
        .await
        .map_err(map_import_error)?
    {
        AliasWrite::Saved { series, widened } => {
            if widened {
                let now = time::now_whole_second();
                search_missing::start_after_add(MediaType::Tv, id, async move {
                    library.search_missing(id, now).await
                });
            }
            Ok(Json(SeriesView::from(*series)))
        }
        AliasWrite::NoSeries => Err(CiderError::NotFound),
        AliasWrite::Refused(refusal) => Err(CiderError::Conflict(refusal.to_string())),
    }
}

/// `DELETE /api/series/{id}` — remove a series and its seasons / episodes /
/// files / history.
#[utoipa::path(
    delete,
    path = "/api/series/{id}",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such series"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn delete_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    require(library)?
        .delete(id, params.into_inner().delete_files)
        .await
        .map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Tv,
        LibraryAction::Removed,
        id,
    ));
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/series/{id}/seasons/{number}` — set a season's monitored flag
/// (cascades to that season's episodes).
#[utoipa::path(
    patch,
    path = "/api/series/{id}/seasons/{number}",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("number" = i64, Path, description = "Season number")
    ),
    request_body = SetMonitoredRequest,
    responses(
        (status = 200, description = "Updated season", body = SeasonView),
        (status = 404, description = "No such series or season"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn set_season_monitored(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, number)): Path<(i64, u16)>,
    body: AppJson<SetMonitoredRequest>,
) -> Result<Json<SeasonView>, CiderError> {
    let library = require(library)?;
    let monitored = body.into_inner().monitored;
    library
        .set_season_monitored(id, number, monitored)
        .await
        .map_err(map_import_error)?
        .map(|season| Json(SeasonView::from(season)))
        .ok_or(CiderError::NotFound)
}

/// `PATCH /api/series/{id}/episodes/{episode_id}` — set an episode's monitored
/// flag.
#[utoipa::path(
    patch,
    path = "/api/series/{id}/episodes/{episode_id}",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id")
    ),
    request_body = SetMonitoredRequest,
    responses(
        (status = 200, description = "Updated episode", body = EpisodeView),
        (status = 404, description = "No such series or episode"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn set_episode_monitored(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, episode_id)): Path<(i64, i64)>,
    body: AppJson<SetMonitoredRequest>,
) -> Result<Json<EpisodeView>, CiderError> {
    let library = require(library)?;
    let monitored = body.into_inner().monitored;
    let Some(episode) = library
        .set_episode_monitored(id, episode_id, monitored)
        .await
        .map_err(map_import_error)?
    else {
        return Err(CiderError::NotFound);
    };
    // The monitor toggle answers just the episode it flipped, without its files or
    // its history: `has_file` is `false`, `size_bytes` is `None`, and the state is
    // computed from that same file-less view (its airing vs now). The per-episode
    // list endpoint carries what the episode holds and its live state.
    let siblings = library.episodes(id).await.map_err(map_import_error)?;
    let air_dates = SeasonAirDates::from_episodes(siblings.iter().map(|row| &row.episode));
    let airing = air_dates.airing(episode.season_id, episode.aired_at);
    let state = episode_state(false, false, airing, time::now_whole_second()).into();
    Ok(Json(EpisodeView::new(episode, false, None, state)))
}

/// `GET /api/series/{id}/episodes` — list a series' episodes.
///
/// Every episode of the series, each with a `has_file` download marker, ordered
/// by season then episode number. The UI groups them by season client-side
/// (season-level counts come from `GET /api/series/{id}`).
#[utoipa::path(
    get,
    path = "/api/series/{id}/episodes",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "The series' episodes", body = [EpisodeView]),
        (status = 404, description = "No such series"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn list_episodes(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<EpisodeView>>, CiderError> {
    let episodes = require(library)?
        .episodes(id)
        .await
        .map_err(map_import_error)?;
    let handles = in_flight_handles(&storage, &clients, &hub).await;
    let downloading = downloading_episode_ids(&storage, &handles, id).await?;
    let unmonitored: Vec<i64> = episodes
        .iter()
        .filter(|row| !row.episode.monitored)
        .map(|row| row.episode.id)
        .collect();
    let best_quality_reached = storage
        .cutoff()
        .best_quality_reached(ActivitySubjectKind::Episode, &unmonitored)
        .await?;
    let file_less: Vec<i64> = episodes
        .iter()
        .filter(|row| !row.has_file)
        .map(|row| row.episode.id)
        .collect();
    let mut removals = storage.episode_history().last_removals(&file_less).await?;
    let now = time::now_whole_second();
    let air_dates = SeasonAirDates::from_episodes(episodes.iter().map(|row| &row.episode));
    let seeking = episode::seeking_better_copies(&storage, id, &episodes, now).await?;
    Ok(Json(
        episodes
            .into_iter()
            .map(|row| {
                let state = episode_state(
                    row.has_file,
                    downloading.contains(&row.episode.id),
                    air_dates.airing(row.episode.season_id, row.episode.aired_at),
                    now,
                )
                .into();
                let copy = EpisodeCopyView {
                    removal: removals
                        .remove(&row.episode.id)
                        .map(EpisodeRemovalView::from),
                    best_quality_reached: best_quality_reached.contains(&row.episode.id),
                    seeks_better_copy: seeking.contains(&row.episode.id),
                };
                EpisodeView::from_with_file(row, state, copy)
            })
            .collect(),
    ))
}

/// `POST /api/series/{id}/search` — manual search at series scope (ranked
/// results, no grab).
#[utoipa::path(
    post,
    path = "/api/series/{id}/search",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such series"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search(id, SearchScope::Series)
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/series/{id}/search-missing` — auto-grab the series' missing episodes.
///
/// Grabs every monitored, file-less episode now (unlike `.../search`, which
/// returns a ranked picker), returning the run tally.
#[utoipa::path(
    post,
    path = "/api/series/{id}/search-missing",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such series"),
        (status = 502, description = "No download client / grab failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_series_missing(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `POST /api/series/{id}/seasons/{number}/search` — manual search at season
/// scope (ranked results, no grab).
#[utoipa::path(
    post,
    path = "/api/series/{id}/seasons/{number}/search",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("number" = i64, Path, description = "Season number")
    ),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such series"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_season(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, number)): Path<(i64, u16)>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search(id, SearchScope::Season(number))
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/series/{id}/episodes/{episode_id}/search` — manual search at
/// single-episode scope (ranked results, no grab).
#[utoipa::path(
    post,
    path = "/api/series/{id}/episodes/{episode_id}/search",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id")
    ),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such series"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_episode(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, episode_id)): Path<(i64, i64)>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search(id, SearchScope::Episode(episode_id))
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/series/{id}/grab` — grab a chosen release at series scope.
#[utoipa::path(
    post,
    path = "/api/series/{id}/grab",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    request_body = GrabSeriesRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 404, description = "No such series"),
        (status = 409, description = "The release is already downloading for this series"),
        (status = 502, description = "Download-client push failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn grab_series(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
    body: AppJson<GrabSeriesRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    grab_for_series(library, id, None, body.into_inner()).await
}

/// `POST /api/series/{id}/seasons/{number}/grab` — grab a chosen release.
///
/// The grab targets the series (the import loop claims TV downloads by series);
/// the season segment only selects which search the chosen release came from.
#[utoipa::path(
    post,
    path = "/api/series/{id}/seasons/{number}/grab",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("number" = i64, Path, description = "Season number")
    ),
    request_body = GrabSeriesRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 404, description = "No such series"),
        (status = 409, description = "The release is already downloading for this series"),
        (status = 502, description = "Download-client push failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn grab_season(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, _number)): Path<(i64, u16)>,
    body: AppJson<GrabSeriesRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    grab_for_series(library, id, None, body.into_inner()).await
}

/// `POST /api/series/{id}/episodes/{episode_id}/grab` — grab a chosen release.
///
/// The grab targets the series and names the episode as the one picked, so its
/// import always replaces the files that episode held before.
#[utoipa::path(
    post,
    path = "/api/series/{id}/episodes/{episode_id}/grab",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id")
    ),
    request_body = GrabSeriesRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 400, description = "The episode is not of this series"),
        (status = 404, description = "No such series"),
        (status = 409, description = "The release is already downloading for this series"),
        (status = 502, description = "Download-client push failure"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn grab_episode(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path((id, episode_id)): Path<(i64, i64)>,
    body: AppJson<GrabSeriesRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    grab_for_series(library, id, Some(episode_id), body.into_inner()).await
}

/// `GET /api/series/{id}/history` — a series' complete episode history, newest
/// first. Unpaged, like the movie and artist history routes.
#[utoipa::path(
    get,
    path = "/api/series/{id}/history",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "History rows", body = [EpisodeHistoryView]),
        (status = 404, description = "No such series"),
        (status = 503, description = "TV library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn series_history(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<EpisodeHistoryView>>, CiderError> {
    let history = require(library)?
        .history(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(
        history.into_iter().map(EpisodeHistoryView::from).collect(),
    ))
}

/// `GET /api/calendar` — the episodes airing, movie cinema and first home
/// releases, and albums releasing in `[start, end)`, ordered by date. Episodes
/// are listed only while the TV library is enabled.
#[utoipa::path(
    get,
    path = "/api/calendar",
    tag = "series",
    params(CalendarParams),
    responses(
        (status = 200, description = "Calendar items", body = [CalendarItemView]),
        (status = 400, description = "Malformed start / end timestamp")
    ),
    security(("api_key" = []))
)]
pub async fn calendar(
    State(storage): State<Storage>,
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    params: AppQuery<CalendarParams>,
) -> Result<Json<Vec<CalendarItemView>>, CiderError> {
    let params = params.into_inner();
    let start = parse_rfc3339("start", &params.start)?;
    let end = parse_rfc3339("end", &params.end)?;
    let items =
        items::in_window(&storage, library.as_deref(), start..end, params.monitored).await?;
    let now = time::now_whole_second();
    Ok(Json(
        items
            .into_iter()
            .map(|item| CalendarItemView::new(item, now))
            .collect(),
    ))
}
