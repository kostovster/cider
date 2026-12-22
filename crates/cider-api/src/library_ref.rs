use std::collections::HashMap;
use std::hash::Hash;

use cider_common::error::CiderError;
use cider_core::{AlbumMetadataSearchResult, MbId, TmdbId};
use cider_storage::{LibraryTitleKind, Storage};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The title of the library a provider's candidate stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LibraryRefView {
    /// Its id in the library.
    pub id: i64,
    /// Whether something of it is on disk, as its list counts it.
    pub held: bool,
}

/// The library's movie of each of `tmdb_ids` it has.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn movies(
    storage: &Storage,
    tmdb_ids: &[TmdbId],
) -> Result<HashMap<TmdbId, LibraryRefView>, CiderError> {
    let movies = storage.library_titles().movies_of(tmdb_ids).await?;
    with_held(storage, LibraryTitleKind::Movie, movies).await
}

/// The library's series of each of `tmdb_ids` it has.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn series(
    storage: &Storage,
    tmdb_ids: &[TmdbId],
) -> Result<HashMap<TmdbId, LibraryRefView>, CiderError> {
    let series = storage.library_titles().series_of(tmdb_ids).await?;
    with_held(storage, LibraryTitleKind::Series, series).await
}

/// The library's artist of each of `mb_ids` it has.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn artists(
    storage: &Storage,
    mb_ids: &[&MbId],
) -> Result<HashMap<MbId, LibraryRefView>, CiderError> {
    let artists = storage.library_titles().artists_of(mb_ids).await?;
    with_held(storage, LibraryTitleKind::Artist, artists).await
}

/// What the library has of an album a provider answered with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlbumStanding {
    /// The album, when it is monitored or on disk; one only listed is left out.
    pub library: Option<LibraryRefView>,
    /// The artist whose album holds the release group, listed ones too; else
    /// the first the library has of those the candidate credits.
    pub artist_id: Option<i64>,
}

/// What the library has of each of `candidates`, in their order.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn albums(
    storage: &Storage,
    candidates: &[AlbumMetadataSearchResult],
) -> Result<Vec<AlbumStanding>, CiderError> {
    let release_groups: Vec<&MbId> = candidates.iter().map(|album| &album.mb_id).collect();
    let credited: Vec<&MbId> = candidates.iter().flat_map(credited_artists).collect();
    let holding = storage.albums().holding_each(&release_groups).await?;
    let artists = storage.library_titles().artists_of(&credited).await?;
    let ids: Vec<i64> = holding.values().map(|album| album.id).collect();
    let held = storage
        .library_titles()
        .held(LibraryTitleKind::Album, &ids)
        .await?;
    Ok(candidates
        .iter()
        .map(|candidate| {
            let album = holding.get(&candidate.mb_id);
            AlbumStanding {
                library: album
                    .map(|album| (album, held.contains(&album.id)))
                    .filter(|(album, held)| *held || album.monitored)
                    .map(|(album, held)| LibraryRefView { id: album.id, held }),
                artist_id: album.map(|album| album.artist_id).or_else(|| {
                    credited_artists(candidate).find_map(|artist| artists.get(artist).copied())
                }),
            }
        })
        .collect())
}

fn credited_artists(candidate: &AlbumMetadataSearchResult) -> impl Iterator<Item = &MbId> {
    candidate
        .credit
        .iter()
        .flat_map(|credit| credit.artists().map(|artist| &artist.mb_id))
}

async fn with_held<K>(
    storage: &Storage,
    kind: LibraryTitleKind,
    titles: HashMap<K, i64>,
) -> Result<HashMap<K, LibraryRefView>, CiderError>
where
    K: Eq + Hash,
{
    let ids: Vec<i64> = titles.values().copied().collect();
    let held = storage.library_titles().held(kind, &ids).await?;
    Ok(titles
        .into_iter()
        .map(|(provider_id, id)| {
            let held = held.contains(&id);
            (provider_id, LibraryRefView { id, held })
        })
        .collect())
}
