//! Artists and albums as their lists and pages show them, put together from what storage holds.

use std::collections::HashMap;

use cider_common::error::CiderError;
use cider_core::{Album, Artist, GrabTargetKind, LibraryState, MonitoredChild};
use cider_storage::{ActivitySubjectKind, AlbumWithArtist, Storage};
use jiff::Timestamp;

use crate::acquisition_routes::view::LastSearchOutcomeView;
use crate::library_state::InFlight;
use crate::movie_routes::error::map_import_error;
use crate::music_routes::port::ArtistLibrary;
use crate::music_routes::shelf::{self, ShelvedAlbum};
use crate::music_routes::view::{
    AlbumListItemView, AlbumNotes, ArtistView, MissingAlbumView, album_library_state,
};

/// Each of `artists` as the artists list serves it, in their order.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn artist_views(
    storage: &Storage,
    library: &dyn ArtistLibrary,
    artists: Vec<Artist>,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<ArtistView>, CiderError> {
    let downloading = in_flight.artists(storage).await?;
    let ids: Vec<i64> = artists.iter().map(|artist| artist.id).collect();
    let counts = library.album_counts(&ids).await.map_err(map_import_error)?;
    // Portrait enrichment (Wikidata P18) resolves for a minority of artists; the
    // rest fall back to their newest album's cover so the grid is not a sea of
    // placeholders. The real enrichment image, when present, always wins.
    let covers = library
        .album_cover_fallbacks(&ids)
        .await
        .map_err(map_import_error)?;
    let mut shelves: HashMap<i64, Vec<ShelvedAlbum>> = HashMap::new();
    for shelved in shelf::monitored_of(storage, &ids, in_flight, now).await? {
        shelves
            .entry(shelved.album.artist_id)
            .or_default()
            .push(shelved);
    }
    Ok(artists
        .into_iter()
        .map(|artist| {
            let shelf = shelves.remove(&artist.id).unwrap_or_default();
            let state = if downloading.contains(&artist.id) {
                LibraryState::Downloading
            } else {
                cider_core::rollup(shelf.iter().map(|shelved| MonitoredChild {
                    state: shelved.state,
                    monitored: shelved.album.monitored,
                }))
            };
            let count = counts.get(&artist.id).copied().unwrap_or_default();
            let missing_albums = shelf
                .iter()
                .filter_map(|shelved| {
                    MissingAlbumView::of(&shelved.album, shelved.facets, shelved.state)
                })
                .collect();
            ArtistView::with_counts(
                with_cover_fallback(artist, &covers),
                count,
                missing_albums,
                state.into(),
            )
        })
        .collect())
}

/// Each of `albums` as the album list serves it, in their order.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub async fn album_views(
    storage: &Storage,
    albums: Vec<AlbumWithArtist>,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Vec<AlbumListItemView>, CiderError> {
    let album_ids: Vec<i64> = albums.iter().map(|entry| entry.album.id).collect();
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&album_ids)
        .await?;
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&album_ids)
        .await?;
    let mut outcomes = storage
        .activity_events()
        .search_outcomes(ActivitySubjectKind::Album, &album_ids)
        .await?;
    Ok(albums
        .into_iter()
        .map(|entry| {
            let facet = facets.get(&entry.album.id).copied().unwrap_or_default();
            let quality = aggregates
                .get(&entry.album.id)
                .and_then(|aggregate| aggregate.dominant_quality)
                .map(|tier| tier.as_str().to_owned());
            let state = album_library_state(
                &entry.album,
                facet,
                in_flight.has(GrabTargetKind::Album, entry.album.id),
                now,
            )
            .into();
            let last_outcome = outcomes
                .remove(&entry.album.id)
                .map(LastSearchOutcomeView::from);
            AlbumListItemView::from_parts(entry, facet, quality, state, last_outcome)
        })
        .collect())
}

pub(super) async fn album_notes(
    storage: &Storage,
    albums: &[Album],
) -> Result<AlbumNotes, CiderError> {
    let ids: Vec<i64> = albums.iter().map(|album| album.id).collect();
    let unmonitored: Vec<i64> = albums
        .iter()
        .filter(|album| !album.monitored)
        .map(|album| album.id)
        .collect();
    Ok(AlbumNotes {
        best_quality_reached: storage
            .cutoff()
            .best_quality_reached(ActivitySubjectKind::Album, &unmonitored)
            .await?,
        edition_judged_at: storage.albums().edition_judged_at(&ids).await?,
    })
}

// The one artist-image rule the artists list and the artist page share: the
// enrichment portrait when one resolved, else the newest album cover from `covers`.
pub(super) fn with_cover_fallback(mut artist: Artist, covers: &HashMap<i64, String>) -> Artist {
    if artist.image_url.is_none() {
        artist.image_url = covers.get(&artist.id).cloned();
    }
    artist
}
