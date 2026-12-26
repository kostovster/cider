//! `/api/albums` and the albums under `/api/artists/{id}`: an album's page, its switches, its
//! searches and its grab.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, MediaType};
use cider_search::ReleaseSearchView;
use cider_storage::Storage;

use crate::change;
use crate::file_delete::DeleteTitleParams;
use crate::grab;
use crate::import_error::map_import_error;
use crate::library_ref;
use crate::library_state::InFlight;
use crate::music_routes::handlers::require;
use crate::music_routes::lists;
use crate::music_routes::port::{ArtistLibrary, TrackWantOutcome};
use crate::time;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

use crate::music_routes::request::{
    AlbumListParams, AlbumLookupParams, GrabAlbumRequest, SetAlbumMonitoredRequest,
    SetTrackMonitoredRequest,
};
use crate::music_routes::view::{
    AlbumCandidateView, AlbumDetailView, AlbumListItemView, AlbumRescanView, AlbumView,
};

/// `POST /api/artists/{id}/albums/{album_id}/grab` acknowledgement: the
/// client-side handle id of the enqueued release, when the client reported one.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct GrabAck {
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id), or `null` when the client reported none.
    pub external_id: Option<String>,
}

/// `GET /api/albums/lookup` — search MusicBrainz for album (release-group)
/// candidates, each carrying the artist-credit the add flow resolves the
/// parent artist from.
#[utoipa::path(
    get,
    path = "/api/albums/lookup",
    tag = "artists",
    params(AlbumLookupParams),
    responses(
        (status = 200, description = "Metadata candidates", body = [AlbumCandidateView]),
        (status = 502, description = "Metadata provider failure"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn lookup_albums(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    params: AppQuery<AlbumLookupParams>,
) -> Result<Json<Vec<AlbumCandidateView>>, CiderError> {
    let params = params.into_inner();
    let library = require(library)?;
    // MusicBrainz refuses a search with no words.
    if params.query.trim().is_empty() {
        return Ok(Json(Vec::new()));
    }
    let candidates = library
        .lookup_albums(&params.query)
        .await
        .map_err(map_import_error)?;
    let standings = library_ref::albums(&storage, &candidates).await?;
    Ok(Json(
        candidates
            .into_iter()
            .zip(standings)
            .map(|(candidate, standing)| AlbumCandidateView::new(candidate, standing))
            .collect(),
    ))
}

/// `GET /api/albums/{id}` — fetch one album's full detail (tracks, file
/// roll-up, recent history), with the owning artist resolved from the album.
#[utoipa::path(
    get,
    path = "/api/albums/{id}",
    tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Album detail", body = AlbumDetailView),
        (status = 404, description = "No such album"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn get_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<AlbumDetailView>, CiderError> {
    let Some(detail) = require(library)?
        .album_detail(id)
        .await
        .map_err(map_import_error)?
    else {
        return Err(CiderError::NotFound);
    };
    let album_is_downloading = InFlight::read(&storage, &hub)
        .await?
        .has(GrabTargetKind::Album, id);
    let notes = lists::album_notes(&storage, std::slice::from_ref(&detail.album)).await?;
    Ok(Json(AlbumDetailView::assemble(
        detail,
        album_is_downloading,
        &notes,
        time::now_whole_second(),
    )))
}

/// `DELETE /api/albums/{id}` — remove an album and its tracks / files / history
/// (FKs cascade); the owning artist is untouched.
///
/// With `delete_files=true` the album's files are removed first, only when
/// every one lies in a music root folder (otherwise the delete fails with
/// nothing removed), then the rows. Absent or `false` removes only the rows.
#[utoipa::path(
    delete,
    path = "/api/albums/{id}",
    tag = "albums",
    params(
        ("id" = i64, Path, description = "Album id"),
        DeleteTitleParams
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "A query key other than delete_files"),
        (status = 404, description = "No such album"),
        (status = 409, description = "A file lies outside every reachable root folder; nothing deleted"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn delete_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
    params: AppQuery<DeleteTitleParams>,
) -> Result<StatusCode, CiderError> {
    let library = require(library)?;
    let delete_files = params.into_inner().delete_files;
    change::run_to_end(async move {
        let album = storage.albums().by_id(id).await?;
        library
            .delete_album(id, delete_files)
            .await
            .map_err(map_import_error)?;
        if let Some(album) = album {
            hub.publish_library(LibraryChange::new(
                MediaType::Music,
                LibraryAction::Changed,
                album.artist_id,
            ));
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// `POST /api/albums/{id}/refresh` — reconcile the album's track files with its
/// folders on disk. Returns the rescan counts and the songs tidied up.
///
/// Duplicate copies are deleted, and files replaced or moved into the album's
/// folder, as the library scan settles them. While `tidy_music_folders` is on,
/// the album's songs then get the folder and names of a new download.
#[utoipa::path(post, path = "/api/albums/{id}/refresh", tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Rescan summary", body = AlbumRescanView),
        (status = 404, description = "No such album"),
        (status = 409, description = "Album folder unreadable; nothing pruned"),
        (status = 503, description = "Music library disabled")))]
pub async fn refresh_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<AlbumRescanView>, CiderError> {
    let library = require(library)?;
    change::run_to_end(async move { library.refresh_album(id).await.map_err(map_import_error) })
        .await
        .map(|refresh| Json(AlbumRescanView::from(refresh)))
}

/// `GET /api/albums` — every album across the library, each with its artist,
/// track counts, and dominant quality, optionally filtered by a case-insensitive
/// title substring and capped at `limit` albums.
///
/// Storage-direct (no orchestrator port), the read-only twin of the
/// metadata-profile listing: the album list needs only persisted rows, so it
/// reads storage rather than driving the `ArtistLibrary` port.
#[utoipa::path(
    get,
    path = "/api/albums",
    tag = "albums",
    params(AlbumListParams),
    responses((status = 200, description = "Albums across the library", body = [AlbumListItemView]))
)]
pub async fn list_albums(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    params: AppQuery<AlbumListParams>,
) -> Result<Json<Vec<AlbumListItemView>>, CiderError> {
    let params = params.into_inner();
    let albums = storage.albums().list_all_with_artist().await?;
    let filtered: Vec<_> = match params.q {
        Some(q) if !q.is_empty() => {
            let needle = q.to_lowercase();
            albums
                .into_iter()
                .filter(|entry| entry.album.title.to_lowercase().contains(&needle))
                .collect()
        }
        _ => albums,
    };
    let filtered: Vec<_> = filtered
        .into_iter()
        .take(params.limit.unwrap_or(usize::MAX))
        .collect();
    let in_flight = InFlight::read(&storage, &hub).await?;
    lists::album_views(&storage, filtered, &in_flight, time::now_whole_second())
        .await
        .map(Json)
}

/// `PATCH /api/artists/{id}/albums/{album_id}` — set an album's monitored flag.
#[utoipa::path(
    patch,
    path = "/api/artists/{id}/albums/{album_id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    request_body = SetAlbumMonitoredRequest,
    responses(
        (status = 200, description = "Updated album", body = AlbumView),
        (status = 404, description = "No such artist or album"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn set_album_monitored(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
    body: AppJson<SetAlbumMonitoredRequest>,
) -> Result<Json<AlbumView>, CiderError> {
    let library = require(library)?;
    let monitored = body.into_inner().monitored;
    library
        .set_album_monitored(id, album_id, monitored)
        .await
        .map_err(map_import_error)?
        .map(|album| Json(AlbumView::from(album)))
        .ok_or(CiderError::NotFound)
}

/// `PATCH /api/artists/{id}/albums/{album_id}/tracks/{track_id}` — set whether
/// a track that is not on the album's standard edition is wanted.
///
/// `monitored: true` wants it again, `false` leaves it optional. The operator's
/// choice sticks: the track refresh never makes a track the operator wanted
/// optional again. A track on the standard edition is always wanted, so `true`
/// is a no-op for it and `false` is refused.
#[utoipa::path(
    patch,
    path = "/api/artists/{id}/albums/{album_id}/tracks/{track_id}",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id"),
        ("track_id" = i64, Path, description = "Track id")
    ),
    request_body = SetTrackMonitoredRequest,
    responses(
        (status = 204, description = "The track stands as asked"),
        (status = 404, description = "No such artist, album or track"),
        (status = 409, description = "The track is on the standard edition and cannot be optional"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn set_track_monitored(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id, track_id)): Path<(i64, i64, i64)>,
    body: AppJson<SetTrackMonitoredRequest>,
) -> Result<StatusCode, CiderError> {
    let wanted = body.into_inner().monitored;
    match require(library)?
        .set_track_wanted(id, album_id, track_id, wanted)
        .await
        .map_err(map_import_error)?
    {
        TrackWantOutcome::Set => Ok(StatusCode::NO_CONTENT),
        TrackWantOutcome::OnStandardEdition => Err(CiderError::Conflict(
            "the track is on the album's standard edition, so it cannot be optional".to_owned(),
        )),
        TrackWantOutcome::NotFound => Err(CiderError::NotFound),
    }
}

/// `POST /api/artists/{id}/albums/{album_id}/search` — manual album search
/// (ranked releases, no grab).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/albums/{album_id}/search",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    responses(
        (status = 200, description = "Ranked releases, and the indexers that failed", body = ReleaseSearchView),
        (status = 404, description = "No such artist or album"),
        (status = 502, description = "Indexer fan-out failure"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn search_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
) -> Result<Json<ReleaseSearchView>, CiderError> {
    let found = require(library)?
        .search_album(id, album_id)
        .await
        .map_err(map_import_error)?;
    Ok(Json(found))
}

/// `POST /api/albums/{id}/search-missing` — auto-grab the album's missing
/// tracks now, with the artist route's machinery, returning the run tally.
#[utoipa::path(
    post,
    path = "/api/albums/{id}/search-missing",
    tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Auto-grab run tally", body = crate::search_missing::SearchMissingView),
        (status = 404, description = "No such album"),
        (status = 502, description = "No download client / grab failure"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn search_album_missing(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path(id): Path<i64>,
) -> Result<Json<crate::search_missing::SearchMissingView>, CiderError> {
    let summary = require(library)?
        .search_album_missing(id, time::now_whole_second())
        .await
        .map_err(map_import_error)?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(summary.into()))
}

/// `POST /api/artists/{id}/albums/{album_id}/grab` — grab a chosen release for
/// an album (pushes it to the download client, records the acquisition).
#[utoipa::path(
    post,
    path = "/api/artists/{id}/albums/{album_id}/grab",
    tag = "artists",
    params(
        ("id" = i64, Path, description = "Artist id"),
        ("album_id" = i64, Path, description = "Album id")
    ),
    request_body = GrabAlbumRequest,
    responses(
        (status = 201, description = "Release grabbed", body = GrabAck),
        (status = 404, description = "No such artist or album"),
        (status = 409, description = "The release is already downloading for this album"),
        (status = 502, description = "Download-client push failure"),
        (status = 503, description = "Music library disabled")
    )
)]
pub async fn grab_album(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    Path((id, album_id)): Path<(i64, i64)>,
    body: AppJson<GrabAlbumRequest>,
) -> Result<(StatusCode, Json<GrabAck>), CiderError> {
    let library = require(library)?;
    let body = body.into_inner();
    let origin = body.origin();
    let release = body.into_release();
    grab::validate_download_url(&release.download_url)?;
    library
        .grab_album(id, album_id, &release, origin, time::now_whole_second())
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
