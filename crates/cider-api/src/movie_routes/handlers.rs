//! `/api/movies` — library CRUD, search, grab, import, history, and the
//! metadata lookup surface.
//!
//! Every handler drives the [`MovieLibrary`] port; the API never names
//! the metadata / download / plex adapter crates.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, ImdbId, MediaType, TmdbId};
use cider_import::{MoviePatch, SearchResult};
use cider_search::ReleaseSearchView;
use cider_storage::{ActivitySubject, ActivitySubjectKind, Storage, TrackedMovie};
use jiff::Timestamp;

use crate::acquisition_routes::movie as acquisition;
use crate::config_routes::time;
use crate::file_delete::DeleteTitleParams;
use crate::grab;
use crate::library_ref;
use crate::library_state::{LibraryStateView, downloading_targets, in_flight_handles};
use crate::movie_routes::error::map_import_error;
use crate::movie_routes::port::MovieLibrary;
use crate::search_missing;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

use crate::movie_routes::request::{
    AddMovieRequest, GrabReleaseRequest, LookupParams, MovieListParams, UpdateMovieRequest,
};
use crate::movie_routes::view::{
    MovieCandidateView, MovieDetailView, MovieHistoryView, MovieView, Searches,
};

/// The reason every movie surface refuses while no TMDB key is configured,
/// naming the setting that enables it.
pub const MOVIES_DISABLED: &str =
    "movie library disabled: set a TMDB API key in Settings → Media servers";

fn require(library: Option<Arc<dyn MovieLibrary>>) -> Result<Arc<dyn MovieLibrary>, CiderError> {
    library.ok_or(CiderError::Unavailable(MOVIES_DISABLED))
}

/// Wire wrapper for a grab acknowledgement: the download-client handle id when
/// the client reported one.
///
/// Its schema is registered as `MovieGrabAck` (via `#[schema(as = ...)]`) so it
/// does not collide with `cider_search::GrabAck` in the OpenAPI components map —
/// the two are distinct wire shapes (this one carries only `external_id`).
#[derive(Debug, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[schema(as = MovieGrabAck)]
pub struct GrabAck {
    /// Client-side handle id, or `null` when the client reported none.
    pub external_id: Option<String>,
}

/// The unified library state of one tracked movie, computed as-if
/// monitored: file → available; else an in-flight grab →
/// downloading; else the release gate decides missing (out) vs upcoming (not
/// out yet, unknown dates included). `downloading` holds the
/// `(kind, target_id)` pairs whose open grab is in flight.
pub(crate) fn movie_library_state(
    tracked: &TrackedMovie,
    downloading: &HashSet<(GrabTargetKind, i64)>,
    now: Timestamp,
) -> LibraryStateView {
    let movie = &tracked.movie;
    let has_file = tracked.last_imported_at.is_some();
    let is_downloading = downloading.contains(&(GrabTargetKind::Movie, movie.id));
    let gate_satisfied = movie.release_dates().is_open(now);
    cider_core::movie_state(has_file, is_downloading, gate_satisfied).into()
}

async fn auto_unmonitored_at<'movie, I>(
    storage: &Storage,
    movies: I,
) -> Result<HashMap<i64, Timestamp>, CiderError>
where
    I: IntoIterator<Item = &'movie TrackedMovie>,
{
    let unmonitored: Vec<i64> = movies
        .into_iter()
        .filter(|tracked| !tracked.movie.monitored)
        .map(|tracked| tracked.movie.id)
        .collect();
    storage
        .activity_events()
        .auto_unmonitored_at(ActivitySubjectKind::Movie, &unmonitored)
        .await
        .map_err(CiderError::from)
}

/// `GET /api/movies` — list tracked movies, optionally filtered.
#[utoipa::path(
    get,
    path = "/api/movies",
    tag = "movies",
    params(MovieListParams),
    responses((status = 200, description = "Tracked movies", body = [MovieView])),
    security(("api_key" = []))
)]
pub async fn list_movies(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    params: AppQuery<MovieListParams>,
) -> Result<Json<Vec<MovieView>>, CiderError> {
    let library = require(library)?;
    let params = params.into_inner();
    let filter = cider_storage::MovieFilter::from(params);
    let movies = library.list(&filter).await.map_err(map_import_error)?;
    let handles = in_flight_handles(&storage, &clients, &hub).await;
    let downloading = downloading_targets(&storage, &handles).await?;
    movie_views(&storage, movies, &downloading, time::now_whole_second())
        .await
        .map(Json)
}

/// Each of `movies` as the movies list serves it, in their order;
/// `downloading` holds the in-flight grab targets.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn movie_views(
    storage: &Storage,
    movies: Vec<TrackedMovie>,
    downloading: &HashSet<(GrabTargetKind, i64)>,
    now: Timestamp,
) -> Result<Vec<MovieView>, CiderError> {
    let ids: Vec<i64> = movies.iter().map(|tracked| tracked.movie.id).collect();
    let notes = auto_unmonitored_at(storage, &movies).await?;
    let mut schedules = acquisition::schedules(storage, &movies, downloading, now).await?;
    let mut outcomes = storage
        .activity_events()
        .search_outcomes(ActivitySubjectKind::Movie, &ids)
        .await?;
    Ok(movies
        .into_iter()
        .map(|tracked| {
            let state = movie_library_state(&tracked, downloading, now);
            let id = tracked.movie.id;
            let searches = Searches {
                auto_unmonitored_at: notes.get(&id).copied(),
                schedule: schedules.remove(&id).unwrap_or_default(),
                last_outcome: outcomes.remove(&id),
            };
            MovieView::from_tracked(tracked, state, searches, now)
        })
        .collect())
}

async fn tracked_view(
    storage: &Storage,
    clients: &cider_search::AdapterCache,
    hub: &EventHub,
    tracked: TrackedMovie,
) -> Result<MovieView, CiderError> {
    let now = time::now_whole_second();
    let handles = in_flight_handles(storage, clients, hub).await;
    let downloading = downloading_targets(storage, &handles).await?;
    let state = movie_library_state(&tracked, &downloading, now);
    let id = tracked.movie.id;
    let searches = Searches {
        auto_unmonitored_at: auto_unmonitored_at(storage, [&tracked])
            .await?
            .get(&id)
            .copied(),
        schedule: acquisition::schedules(storage, [&tracked], &downloading, now)
            .await?
            .remove(&id)
            .unwrap_or_default(),
        last_outcome: storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Movie(id)])
            .await?,
    };
    Ok(MovieView::from_tracked(tracked, state, searches, now))
}

/// `GET /api/movies/lookup` — search the metadata provider for candidates.
#[utoipa::path(
    get,
    path = "/api/movies/lookup",
    tag = "movies",
    params(LookupParams),
    responses(
        (status = 200, description = "Metadata candidates", body = [MovieCandidateView]),
        (status = 502, description = "Metadata provider failure")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_movies(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    params: AppQuery<LookupParams>,
) -> Result<Json<Vec<MovieCandidateView>>, CiderError> {
    let library = require(library)?;
    let params = params.into_inner();
    let candidates = library
        .lookup(&params.query, params.year)
        .await
        .map_err(map_import_error)?;
    let ids: Vec<TmdbId> = candidates
        .iter()
        .map(|candidate| candidate.tmdb_id)
        .collect();
    let held = library_ref::movies(&storage, &ids).await?;
    Ok(Json(
        candidates
            .into_iter()
            .map(|candidate| {
                let library = held.get(&candidate.tmdb_id).copied();
                MovieCandidateView::new(candidate, library)
            })
            .collect(),
    ))
}

/// `GET /api/movies/lookup/{tmdb_id}` — full metadata detail by TMDB id.
#[utoipa::path(
    get,
    path = "/api/movies/lookup/{tmdb_id}",
    tag = "movies",
    params(("tmdb_id" = i64, Path, description = "TMDB id")),
    responses(
        (status = 200, description = "Metadata detail", body = MovieDetailView),
        (status = 400, description = "Invalid TMDB id"),
        (status = 502, description = "Metadata provider failure")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_movie_detail(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(tmdb_id): Path<i64>,
) -> Result<Json<MovieDetailView>, CiderError> {
    let tmdb = TmdbId::try_from(tmdb_id).map_err(|err| CiderError::BadRequest(err.to_string()))?;
    let library = require(library)?;
    let detail = library.detail(tmdb).await.map_err(map_import_error)?;
    Ok(Json(MovieDetailView::from(detail)))
}

/// `GET /api/movies/lookup/imdb/{imdb_id}` — full metadata detail by IMDb id.
#[utoipa::path(
    get,
    path = "/api/movies/lookup/imdb/{imdb_id}",
    tag = "movies",
    params(("imdb_id" = String, Path, description = "IMDb id (tt\\d+)")),
    responses(
        (status = 200, description = "Metadata detail", body = MovieDetailView),
        (status = 400, description = "Malformed IMDb id"),
        (status = 404, description = "No movie linked to that IMDb id"),
        (status = 502, description = "Metadata provider failure")
    ),
    security(("api_key" = []))
)]
pub async fn lookup_movie_by_imdb(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(imdb_id): Path<String>,
) -> Result<Json<MovieDetailView>, CiderError> {
    let imdb = ImdbId::try_from(imdb_id).map_err(|err| CiderError::BadRequest(err.to_string()))?;
    require(library)?
        .detail_by_imdb(&imdb)
        .await
        .map_err(map_import_error)?
        .map(|detail| Json(MovieDetailView::from(detail)))
        .ok_or(CiderError::NotFound)
}

/// `GET /api/movies/{id}` — fetch one tracked movie.
#[utoipa::path(
    get,
    path = "/api/movies/{id}",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Movie", body = MovieView),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn get_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<MovieView>, CiderError> {
    let tracked = require(library)?
        .get(id)
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    tracked_view(&storage, &clients, &hub, tracked)
        .await
        .map(Json)
}

/// `POST /api/movies` — add a movie from a TMDB id, then search it for missing
/// on a task of its own, which the answer does not wait for.
#[utoipa::path(
    post,
    path = "/api/movies",
    tag = "movies",
    request_body = AddMovieRequest,
    responses(
        (status = 201, description = "Added movie", body = MovieView),
        (status = 400, description = "Invalid id or unknown field"),
        (status = 409, description = "Movie already tracked"),
        (status = 502, description = "Metadata provider failure")
    ),
    security(("api_key" = []))
)]
pub async fn add_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(hub): State<EventHub>,
    body: AppJson<AddMovieRequest>,
) -> Result<(StatusCode, Json<MovieView>), CiderError> {
    let request = body.into_inner().into_domain()?;
    let library = require(library)?;
    let now = time::now_whole_second();
    let movie = library.add(&request, now).await.map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Movies,
        LibraryAction::Added,
        movie.id,
    ));
    let id = movie.id;
    search_missing::start_after_add(MediaType::Movies, id, async move {
        library.search_missing(id, now).await
    });
    // A freshly-added movie is file-less and not yet grabbed: the gate alone
    // decides missing (open) vs upcoming (closed) — no queue read needed.
    let gate_satisfied = movie.release_dates().is_open(now);
    let state = cider_core::movie_state(false, false, gate_satisfied).into();
    Ok((
        StatusCode::CREATED,
        Json(MovieView::from_movie(movie, state, now)),
    ))
}

/// `PATCH /api/movies/{id}` — partial update of a movie's editable placement.
///
/// An absent field is left unchanged. A present `root_folder_id` /
/// `quality_profile_id` must reference an existing movies-type row, else 400;
/// an unknown field is a 400; an empty body is a no-op that returns the
/// unchanged movie.
#[utoipa::path(
    patch,
    path = "/api/movies/{id}",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    request_body = UpdateMovieRequest,
    responses(
        (status = 200, description = "Updated movie", body = MovieView),
        (status = 400, description = "Unknown field or invalid reference"),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn update_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
    body: AppJson<UpdateMovieRequest>,
) -> Result<Json<MovieView>, CiderError> {
    let library = require(library)?;
    let patch = MoviePatch::from(body.into_inner());
    if library
        .update(id, &patch)
        .await
        .map_err(map_import_error)?
        .is_none()
    {
        return Err(CiderError::NotFound);
    }
    // Re-read the tracked movie so the response carries the live library state
    // (file presence + in-flight overlay), not just the patched placement.
    let tracked = library
        .get(id)
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    tracked_view(&storage, &clients, &hub, tracked)
        .await
        .map(Json)
}

/// `DELETE /api/movies/{id}` — remove a movie and its files / history rows.
///
/// With `delete_files=true` the movie's files are removed first, only when
/// every one lies in a movies root folder (a file already gone counts as
/// removed); otherwise nothing is removed and the delete fails with the rows
/// kept. Absent or `false` leaves the files in place.
#[utoipa::path(
    delete,
    path = "/api/movies/{id}",
    tag = "movies",
    params(
        ("id" = i64, Path, description = "Movie id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such movie"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    require(library)?
        .delete(id, params.into_inner().delete_files)
        .await
        .map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Movies,
        LibraryAction::Removed,
        id,
    ));
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/movies/{id}/history` — a movie's audit trail, newest first.
#[utoipa::path(
    get,
    path = "/api/movies/{id}/history",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "History rows", body = [MovieHistoryView]),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn movie_history(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<MovieHistoryView>>, CiderError> {
    let history = require(library)?
        .history(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(
        history.into_iter().map(MovieHistoryView::from).collect(),
    ))
}

/// `POST /api/movies/{id}/refresh` — re-fetch the movie's metadata from its
/// provider, overwrite the metadata columns, and return the refreshed movie.
#[utoipa::path(
    post,
    path = "/api/movies/{id}/refresh",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Refreshed movie", body = MovieView),
        (status = 404, description = "No such movie"),
        (status = 502, description = "Metadata provider failure")
    ),
    security(("api_key" = []))
)]
pub async fn refresh_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(clients): State<cider_search::AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<MovieView>, CiderError> {
    let library = require(library)?;
    library
        .refresh_movie(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    // Re-read the tracked movie so the response carries the live library state.
    let tracked = library
        .get(id)
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    tracked_view(&storage, &clients, &hub, tracked)
        .await
        .map(Json)
}

/// `POST /api/movies/{id}/search-missing` — auto-grab the movie now if wanted.
///
/// Searches and grabs as the background movie search does, a better copy of a
/// movie holding a file below its profile's cutoff included (not the interactive
/// search, which returns a ranked picker), returning the run tally.
#[utoipa::path(
    post,
    path = "/api/movies/{id}/search-missing",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such movie"),
        (status = 502, description = "No download client / grab failure")
    ),
    security(("api_key" = []))
)]
pub async fn search_movie_missing(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `POST /api/movies/{id}/search` — the operator's search for the movie, run
/// whatever its release dates say (ranked results, no grab).
#[utoipa::path(
    post,
    path = "/api/movies/{id}/search",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such movie"),
        (status = 502, description = "Indexer fan-out failure")
    ),
    security(("api_key" = []))
)]
pub async fn search_movie(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/movies/{id}/grab` — grab a chosen release for a movie.
#[utoipa::path(
    post,
    path = "/api/movies/{id}/grab",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    request_body = GrabReleaseRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 404, description = "No such movie"),
        (status = 409, description = "The release is already downloading for this movie"),
        (status = 502, description = "Download-client push failure")
    ),
    security(("api_key" = []))
)]
pub async fn grab_release(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    Path(id): Path<i64>,
    body: AppJson<GrabReleaseRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    let release = SearchResult::from(body.into_inner());
    grab::validate_download_url(&release.download_url)?;
    let external_id = require(library)?
        .grab(id, &release, time::now_whole_second())
        .await
        .map_err(map_import_error)?;
    Ok((StatusCode::CREATED, Json(GrabAck { external_id })))
}
