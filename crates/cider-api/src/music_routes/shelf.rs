use std::collections::HashSet;

use cider_common::error::CiderError;
use cider_core::{Album, LibraryState};
use cider_storage::{AlbumTrackFacets, Storage};
use jiff::Timestamp;

use crate::music_routes::view;

pub struct ShelvedAlbum {
    pub album: Album,
    pub facets: AlbumTrackFacets,
    pub state: LibraryState,
}

/// Every monitored album, by title, with its facets and its state at `now`;
/// `downloading` holds the ids of the albums a grab is bringing.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn monitored(
    storage: &Storage,
    downloading: &HashSet<i64>,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let albums = storage.albums().monitored().await?;
    shelve(storage, albums, downloading, now).await
}

/// The monitored albums of `artist_ids`, by title, with their facets and their
/// state at `now`; `downloading` holds the ids of the albums a grab is bringing.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn monitored_of(
    storage: &Storage,
    artist_ids: &[i64],
    downloading: &HashSet<i64>,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let albums = storage.albums().monitored_of(artist_ids).await?;
    shelve(storage, albums, downloading, now).await
}

async fn shelve(
    storage: &Storage,
    albums: Vec<Album>,
    downloading: &HashSet<i64>,
    now: Timestamp,
) -> Result<Vec<ShelvedAlbum>, CiderError> {
    let ids: Vec<i64> = albums.iter().map(|album| album.id).collect();
    let facets = storage.albums().list_track_facets_for_albums(&ids).await?;
    Ok(albums
        .into_iter()
        .map(|album| {
            let facets = facets.get(&album.id).copied().unwrap_or_default();
            let is_downloading = downloading.contains(&album.id);
            ShelvedAlbum {
                state: view::album_library_state(&album, facets, is_downloading, now),
                facets,
                album,
            }
        })
        .collect())
}
