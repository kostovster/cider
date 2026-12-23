//! `/api/artists`: an artist's delete, its searches and its history.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::MediaType;
use cider_search::ReleaseSearchView;

use crate::config_routes::time;
use crate::file_delete::DeleteTitleParams;
use crate::movie_routes::error::map_import_error;
use crate::music_routes::handlers::require;
use crate::music_routes::port::ArtistLibrary;
use crate::music_routes::view::TrackHistoryView;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `DELETE /api/artists/{id}` — remove an artist and its albums / tracks /
/// files / history (FKs cascade).
///
/// With `delete_files=true` every album's files are removed first, only when
/// every one lies in a music root folder.
#[utoipa::path(
    delete,
    path = "/api/artists/{id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such artist"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn delete_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    require(library)?
        .delete(id, params.into_inner().delete_files)
        .await
        .map_err(map_import_error)?;
    hub.publish_library(LibraryChange::new(
        MediaType::Music,
        LibraryAction::Removed,
        id,
    ));
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/artists/{id}/search` — manual artist-scope search across the
/// artist's monitored albums (combined ranked releases, best first, no grab).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/search",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such artist"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_artist(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search_artist(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/artists/{id}/search-missing` — auto-grab the artist's wanted albums.
///
/// Grabs every monitored, file-less album now (unlike `.../search`, which returns
/// a ranked picker), returning the run tally.
#[utoipa::path(
    post,
    path = "/api/artists/{id}/search-missing",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such artist"),
        (status = 502, description = "No download client / grab failure"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_artist_missing(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `GET /api/artists/{id}/history` — an artist's track history, newest first.
#[utoipa::path(
    get,
    path = "/api/artists/{id}/history",
    tag = "artists",
    params(("id" = i64, Path, description = "Artist id")),
    responses(
        (status = 200, description = "History rows", body = [TrackHistoryView]),
        (status = 404, description = "No such artist"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn artist_history(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<TrackHistoryView>>, CiderError> {
    let history = require(library)?
        .history(id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(
        history.into_iter().map(TrackHistoryView::from).collect(),
    ))
}
