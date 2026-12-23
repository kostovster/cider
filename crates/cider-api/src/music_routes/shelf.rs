use cider_common::error::CiderError;
use cider_core::{Album, GrabTargetKind, LibraryState};
use cider_storage::{AlbumTrackFacets, Storage};
use jiff::Timestamp;

use crate::library_state::InFlight;
use crate::music_routes::view;

pub struct ShelvedAlbum {
    pub album: Album,
    pub facets: AlbumTrackFacets,
    pub state: LibraryState,
}

/// Every monitored album, by title, with its facets and its state at `now`.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn monitored(
    storage: &Storage,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let albums = storage.albums().monitored().await?;
    shelve(storage, albums, in_flight, now).await
}

/// The monitored albums of `artist_ids`, by title, with their facets and their
/// state at `now`.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn monitored_of(
    storage: &Storage,
    artist_ids: &[i64],
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let albums = storage.albums().monitored_of(artist_ids).await?;
    shelve(storage, albums, in_flight, now).await
}

async fn shelve(
    storage: &Storage,
    albums: Vec<Album>,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let ids: Vec<i64> = albums.iter().map(|album| album.id).collect();
    let facets = storage.albums().list_track_facets_for_albums(&ids).await?;
    Ok(albums
        .into_iter()
        .map(|album| {
            let facets = facets.get(&album.id).copied().unwrap_or_default();
            let is_downloading = in_flight.has(GrabTargetKind::Album, album.id);
            ShelvedAlbum {
                state: view::album_library_state(&album, facets, is_downloading, now),
                facets,
                album,
            }
        })
        .collect())
}
