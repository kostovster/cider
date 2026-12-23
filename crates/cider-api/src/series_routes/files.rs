//! `/api/series/{id}/episodes/{episode_id}/files` — the imported-file surface
//! for episodes.
//!
//! Deleting a multi-episode file removes it for every
//! episode it backs (one file on disk cannot be removed for one episode
//! only); each backed episode gets a `deleted` history row so the audit trail
//! explains the vanished file on every sibling.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{EpisodeHistoryKind, MediaType};
use cider_storage::{NewEpisodeHistory, Storage};

use crate::config_routes::time;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams};
use crate::search_missing;
use crate::series_routes::handlers;
use crate::series_routes::port::SeriesLibrary;
use crate::series_routes::view::{EpisodeFileView, SeriesOwnedFilesView};
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/series/{id}/episodes/{episode_id}/files` — list the imported
/// files backing an episode.
#[utoipa::path(
    get,
    path = "/api/series/{id}/episodes/{episode_id}/files",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id")
    ),
    responses(
        (status = 200, description = "Files backing the episode", body = [EpisodeFileView]),
        (status = 404, description = "No such series or episode")
    ),
    security(("api_key" = []))
)]
pub async fn list_episode_files(
    State(storage): State<Storage>,
    Path((id, episode_id)): Path<(i64, i64)>,
) -> Result<Json<Vec<EpisodeFileView>>, CiderError> {
    require_episode_in_series(&storage, id, episode_id).await?;
    let files = storage.episode_files();
    let backing = files.for_episode(episode_id).await?;
    let mut views = Vec::with_capacity(backing.len());
    for file in backing {
        let episode_ids = files.episode_ids(file.id).await?;
        views.push(EpisodeFileView::new(file, episode_ids));
    }
    Ok(Json(views))
}

/// `GET /api/series/{id}/owned-files` — how many files, and how many bytes, a
/// delete of the series with `delete_files` would remove.
#[utoipa::path(
    get,
    path = "/api/series/{id}/owned-files",
    tag = "series",
    params(("id" = i64, Path, description = "Series id")),
    responses(
        (status = 200, description = "The files the series delete would remove", body = SeriesOwnedFilesView),
        (status = 404, description = "No such series")
    ),
    security(("api_key" = []))
)]
pub async fn series_owned_files(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<SeriesOwnedFilesView>, CiderError> {
    let series = storage.series();
    series.by_id(id).await?.ok_or(CiderError::NotFound)?;
    let owned = series.owned_files(id).await?;
    Ok(Json(owned.into()))
}

/// `DELETE /api/series/{id}/episodes/{episode_id}/files/{file_id}` — remove
/// one imported file.
///
/// 404 when the series, episode, or file does not exist, when the episode
/// belongs to a different series, when the file is not the echoed one (the id
/// now names another file), when it does not back
/// the addressed episode, or when it is removed or replaced while the delete
/// runs. With `delete_from_disk=true` the on-disk file is removed first, only
/// when it lies in a TV root folder (409 with nothing removed otherwise; a file
/// already gone counts as removed). The row delete (its episode links cascade
/// away), a `deleted` history row for **every** episode the file backed — a
/// multi-episode file disappears for its siblings too, and their trails must
/// say why — and any blocklist entry then commit together or not at all. A
/// storage failure therefore leaves the database unchanged, though with
/// `delete_from_disk=true` the file may already be gone from disk; retrying
/// completes the delete.
///
/// `get_another_copy=true` monitors every episode the file backed, never its
/// season, in that same commit and then searches the series' missing episodes on
/// a task of its own, which the answer does not wait for.
#[utoipa::path(
    delete,
    path = "/api/series/{id}/episodes/{episode_id}/files/{file_id}",
    tag = "series",
    params(
        ("id" = i64, Path, description = "Series id"),
        ("episode_id" = i64, Path, description = "Episode id"),
        ("file_id" = i64, Path, description = "Episode-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such series, episode, or file"),
        (status = 409, description = "The file lies outside every reachable TV root folder; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the TV library is not configured; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_episode_file(
    State(library): State<Option<Arc<dyn SeriesLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((id, episode_id, file_id)): Path<(i64, i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    require_episode_in_series(&storage, id, episode_id).await?;
    let files = storage.episode_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let backed = files.episode_ids(file_id).await?;
    if !backed.contains(&episode_id) {
        return Err(CiderError::NotFound);
    }
    let origin = file_delete::resolve_origin(&storage, purpose, file.grab_id, None).await?;
    let outcome = file_delete::commit(
        &storage,
        MediaType::Tv,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            let history: Vec<NewEpisodeHistory> = backed
                .iter()
                .map(|&backed_episode| NewEpisodeHistory {
                    episode_id: backed_episode,
                    kind: EpisodeHistoryKind::Deleted,
                    release_title: None,
                    quality: file.quality,
                    error: None,
                    created_at: now,
                    grab_id: None,
                })
                .collect();
            files
                .delete_recorded(file_id, &file.path, file.grab_id, &history, asked)
                .await
        },
    )
    .await?;
    file_delete::trace(
        "episode",
        episode_id,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
    );
    hub.publish_library(LibraryChange::new(
        MediaType::Tv,
        LibraryAction::Changed,
        id,
    ));
    if let Some(library) = searched_by {
        search_missing::start_after_add(hub, MediaType::Tv, id, async move {
            library.search_missing(id, time::now_whole_second()).await
        });
    }
    Ok(Json(outcome))
}

async fn require_episode_in_series(
    storage: &Storage,
    id: i64,
    episode_id: i64,
) -> Result<(), CiderError> {
    storage
        .episodes()
        .by_id(episode_id)
        .await?
        .filter(|episode| episode.series_id == id)
        .map(|_episode| ())
        .ok_or(CiderError::NotFound)
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod blocklist_grain_test;
