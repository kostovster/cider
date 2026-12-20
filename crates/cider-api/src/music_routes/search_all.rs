//! `POST /api/albums/search-missing` — search every missing album in one run on
//! its own task, reporting its progress as `missing_search.progress` frames.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use cider_common::error::CiderError;
use cider_storage::Storage;
use tracing::Instrument as _;

use crate::config_routes::time;
use crate::music_routes::handlers::require;
use crate::music_routes::port::ArtistLibrary;
use crate::search_missing::{MissingSearchProgress, SearchMissingSummary};
use crate::ws::EventHub;

/// `POST /api/albums/search-missing` — start searching every artist with a
/// missing album, most missing first, each with the artist's search-missing.
#[utoipa::path(
    post,
    path = "/api/albums/search-missing",
    tag = "albums",
    responses(
        (status = 202, description = "The run started; its progress follows on /ws", body = MissingSearchProgress),
        (status = 409, description = "A search of every missing album is already running"),
        (status = 503, description = "Music library disabled")
    ),
    security(("api_key" = []))
)]
pub async fn search_all_missing(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
) -> Result<(StatusCode, Json<MissingSearchProgress>), CiderError> {
    let library = require(library)?;
    let artists = walk(&storage).await?;
    let progress = MissingSearchProgress::start(artists.len());
    if hub.try_start_missing_search(progress) {
        if !progress.is_finished() {
            tokio::spawn(run(library, hub, artists, progress).in_current_span());
        }
        Ok((StatusCode::ACCEPTED, Json(progress)))
    } else {
        Err(CiderError::Conflict(
            "a search of every missing album is already running".to_owned(),
        ))
    }
}

async fn walk(storage: &Storage) -> Result<Vec<i64>, CiderError> {
    let artists = storage.artists().list().await?;
    let ids: Vec<i64> = artists.iter().map(|artist| artist.id).collect();
    let rollups = storage
        .albums()
        .album_rollup_for_artists(&ids, time::now_whole_second().as_second())
        .await?;
    let mut missing: Vec<(u32, String, i64)> = artists
        .into_iter()
        .filter_map(|artist| {
            let count = rollups.get(&artist.id)?.albums_missing_released_tracks;
            (0 < count).then_some((count, artist.name, artist.id))
        })
        .collect();
    missing.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(missing.into_iter().map(|(_, _, id)| id).collect())
}

async fn run(
    library: Arc<dyn ArtistLibrary>,
    hub: EventHub,
    artists: Vec<i64>,
    mut progress: MissingSearchProgress,
) {
    for artist_id in artists {
        let summary = match library
            .search_missing(artist_id, time::now_whole_second())
            .await
        {
            Ok(summary) => summary.unwrap_or_default(),
            Err(err) => {
                tracing::warn!(artist_id, error = %err, "search of every missing album: an artist's search failed; continuing");
                SearchMissingSummary::errored()
            }
        };
        progress = progress.artist_done(summary);
        hub.publish_missing_search(progress);
    }
}
