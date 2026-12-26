//! `/api/albums/{album_id}/files` — the imported-file surface for the music
//! library.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{EditionExtra, MediaType, Track};
use cider_import::AdoptionLock;
use cider_storage::Storage;

use crate::change;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams};
use crate::music_routes::handlers;
use crate::music_routes::port::ArtistLibrary;
use crate::music_routes::view::TrackFileView;
use crate::search_missing;
use crate::time;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/albums/{album_id}/files` — list every imported file backing the
/// album's tracks.
#[utoipa::path(
    get,
    path = "/api/albums/{album_id}/files",
    tag = "albums",
    params(("album_id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Files backing the album", body = [TrackFileView]),
        (status = 404, description = "No such album")
    )
)]
pub async fn list_album_files(
    State(storage): State<Storage>,
    Path(album_id): Path<i64>,
) -> Result<Json<Vec<TrackFileView>>, CiderError> {
    if storage.albums().by_id(album_id).await?.is_none() {
        return Err(CiderError::NotFound);
    }
    let tracks: HashMap<i64, Track> = storage
        .tracks()
        .by_album(album_id)
        .await?
        .into_iter()
        .map(|track| (track.id, track))
        .collect();
    let files = storage.track_files().by_album(album_id).await?;
    let grabs: Vec<i64> = files.iter().filter_map(|file| file.grab_id).collect();
    let item_grabs = storage.grab_tracks().item_grabs_among(&grabs).await?;
    let views = files
        .into_iter()
        .filter_map(|file| {
            // A track added between the two reads is not listed yet.
            let track = tracks.get(&file.track_id)?;
            let grabbed_alone = file.grab_id.is_some_and(|grab| item_grabs.contains(&grab));
            Some(TrackFileView::new(file, track, grabbed_alone))
        })
        .collect();
    Ok(Json(views))
}

/// `DELETE /api/albums/{album_id}/files/{file_id}` — remove one imported file.
///
/// 404 when the file does not exist, when it is not the echoed one (the id now
/// names another file), when its track does not belong
/// to the addressed album (an unknown album likewise cannot match any track),
/// or when it is removed or replaced while the delete runs. With
/// `delete_from_disk=true` the on-disk file is removed first, only when it lies
/// in a music root folder (409 with nothing removed otherwise; a file already
/// gone counts as removed). The row delete, a `deleted` history row on the
/// file's track and any blocklist entry then commit together or not at all; the
/// track / album / artist and their monitored state stay. A storage failure
/// therefore leaves the database unchanged, though with `delete_from_disk=true`
/// the file may already be gone from disk; retrying completes the delete.
///
/// `get_another_copy=true` monitors the album in that same commit and then
/// searches its missing tracks on a task of its own, which the answer does not
/// wait for. An optional track, which is never searched for, answers 409 with
/// nothing deleted.
#[utoipa::path(
    delete,
    path = "/api/albums/{album_id}/files/{file_id}",
    tag = "albums",
    params(
        ("album_id" = i64, Path, description = "Album id"),
        ("file_id" = i64, Path, description = "Track-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such album or file"),
        (status = 409, description = "The file lies outside every reachable music root folder, or another copy of an optional track was asked for; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the music library is not configured; nothing deleted")
    )
)]
pub async fn delete_album_file(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(adoptions): State<AdoptionLock>,
    Path((album_id, file_id)): Path<(i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    change::run_to_end(async move {
        let deleted = {
            // Held from the read of the row to its delete, so the file does not
            // move in between and its path never comes to name another song's.
            let _turn = if purpose.leaves_disk() {
                Some(adoptions.turn().await)
            } else {
                None
            };
            delete_listed(&storage, album_id, file_id, &params).await?
        };
        hub.publish_library(LibraryChange::new(
            MediaType::Music,
            LibraryAction::Changed,
            deleted.artist_id,
        ));
        if let Some(library) = searched_by {
            search_missing::start_after_add(hub, MediaType::Music, deleted.artist_id, async move {
                library
                    .search_album_missing(album_id, time::now_whole_second())
                    .await
            });
        }
        Ok(Json(deleted.outcome))
    })
    .await
}

struct Deleted {
    artist_id: i64,
    outcome: DeleteFileOutcome,
}

async fn delete_listed(
    storage: &Storage,
    album_id: i64,
    file_id: i64,
    params: &DeleteFileParams,
) -> Result<Deleted, CiderError> {
    let purpose = params.purpose();
    let files = storage.track_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let track = storage
        .tracks()
        .by_id(file.track_id)
        .await?
        .filter(|track| track.album_id == album_id)
        .ok_or(CiderError::NotFound)?;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await?
        .ok_or(CiderError::NotFound)?
        .artist_id;
    if purpose.gets_another() {
        refuse_unsearched(storage, &track).await?;
    }
    let origin =
        file_delete::resolve_origin(storage, purpose, file.grab_id, Some(track.id)).await?;
    let outcome = file_delete::commit(
        storage,
        MediaType::Music,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            files
                .delete_recorded(file_id, &file.path, track.id, file.grab_id, now, asked)
                .await
        },
    )
    .await?;
    file_delete::trace(
        "track",
        track.id,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
    );
    Ok(Deleted { artist_id, outcome })
}

async fn refuse_unsearched(storage: &Storage, track: &Track) -> Result<(), CiderError> {
    let extras = storage.tracks().edition_extras(track.album_id).await?;
    match extras.get(&track.id) {
        Some(EditionExtra::Optional) => Err(CiderError::Conflict(
            "This track is optional, so cider never looks for a copy of it. Mark the track as \
             wanted first, or delete its file without getting another copy."
                .to_owned(),
        )),
        Some(EditionExtra::Wanted) | None => Ok(()),
    }
}

#[cfg(test)]
mod test;

#[cfg(test)]
mod blocklist_grain_test;

#[cfg(test)]
mod turn_test;
