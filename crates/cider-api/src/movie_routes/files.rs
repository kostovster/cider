//! `/api/movies/{id}/files` — the imported-file surface for the movies UI.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{MediaType, MovieHistoryKind};
use cider_storage::{NewMovieHistory, Storage};

use crate::config_routes::time;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams, DeletePurpose};
use crate::movie_routes::handlers;
use crate::movie_routes::port::MovieLibrary;
use crate::movie_routes::view::MovieFileView;
use crate::search_missing;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/movies/{id}/files` — list the imported files backing a movie.
#[utoipa::path(
    get,
    path = "/api/movies/{id}/files",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Files backing the movie", body = [MovieFileView]),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn list_movie_files(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<MovieFileView>>, CiderError> {
    if storage.movies().by_id(id).await?.is_none() {
        return Err(CiderError::NotFound);
    }
    let files = storage.movie_files().by_movie(id).await?;
    Ok(Json(files.into_iter().map(MovieFileView::from).collect()))
}

/// `DELETE /api/movies/{id}/files/{file_id}` — remove one imported file.
///
/// 404 when the movie does not exist, when the file does not exist, when the
/// file exists but belongs to a different movie or is not the echoed one (the
/// id now names another file), or when it is removed or replaced while the
/// delete runs. With `delete_from_disk=true` the on-disk file is removed first,
/// only when it lies in a movies root folder (409 with nothing removed
/// otherwise; a file already gone counts as removed); the row delete, its
/// `deleted` history row and any blocklist entry then commit together or not at
/// all. A storage failure therefore leaves the database unchanged, though with
/// `delete_from_disk=true` the file may already be gone from disk; retrying
/// completes the delete.
///
/// `get_another_copy=true` monitors the movie in that same commit and then
/// searches it on a task of its own, which the answer does not wait for.
#[utoipa::path(
    delete,
    path = "/api/movies/{id}/files/{file_id}",
    tag = "movies",
    params(
        ("id" = i64, Path, description = "Movie id"),
        ("file_id" = i64, Path, description = "Movie-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such movie or file"),
        (status = 409, description = "The file lies outside every reachable movies root folder; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the movie library is not configured; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_movie_file(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((id, file_id)): Path<(i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    let files = storage.movie_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| file.movie_id == id && params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let origin = file_delete::resolve_origin(&storage, purpose, file.grab_id, None).await?;
    let outcome = file_delete::commit(
        &storage,
        MediaType::Movies,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            let history = NewMovieHistory {
                movie_id: id,
                event: MovieHistoryKind::Deleted,
                detail: Some(deleted_detail(&file.path, purpose)),
                created_at: now,
            };
            files
                .delete_recorded(file_id, &file.path, file.grab_id, &history, asked)
                .await
        },
    )
    .await?;
    file_delete::trace("movie", id, file_id, &file.path, purpose, origin.as_ref());
    hub.publish_library(LibraryChange::new(
        MediaType::Movies,
        LibraryAction::Changed,
        id,
    ));
    if let Some(library) = searched_by {
        search_missing::start_after_add(hub, MediaType::Movies, id, async move {
            library.search_missing(id, time::now_whole_second()).await
        });
    }
    Ok(Json(outcome))
}

// The `movie_history.detail` for a manual delete: the path that went and whether it left the disk, so the row answers "what happened to my file?" without a second lookup.
fn deleted_detail(path: &str, purpose: DeletePurpose) -> String {
    let disposition = if purpose.leaves_disk() {
        "removed from disk"
    } else {
        "row removed, file left on disk"
    };
    format!("operator deleted {path} ({disposition})")
}

#[cfg(test)]
mod test;
