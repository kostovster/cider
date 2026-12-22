//! `POST /api/albums/search-missing` — search every missing album in one run on
//! its own task, reporting its progress as `missing_search.progress` frames.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use cider_common::error::CiderError;
use cider_core::LibraryState;
use cider_search::AdapterCache;
use cider_storage::Storage;
use tracing::Instrument as _;

use crate::config_routes::time;
use crate::music_routes::handlers::{self, require};
use crate::music_routes::port::ArtistLibrary;
use crate::music_routes::shelf;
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
    State(clients): State<AdapterCache>,
) -> Result<(StatusCode, Json<MissingSearchProgress>), CiderError> {
    let library = require(library)?;
    let artists = walk(&storage, &clients, &hub).await?;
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

async fn walk(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
) -> Result<Vec<i64>, CiderError> {
    let (_, downloading_albums) = handlers::downloading_music(storage, clients, hub).await?;
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for shelved in shelf::monitored(storage, &downloading_albums, time::now_whole_second()).await? {
        if shelved.state == LibraryState::Missing {
            *counts.entry(shelved.album.artist_id).or_default() += 1;
        }
    }
    let mut missing: Vec<(usize, String, i64)> = storage
        .artists()
        .list()
        .await?
        .into_iter()
        .filter_map(|artist| {
            counts
                .get(&artist.id)
                .map(|count| (*count, artist.name, artist.id))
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
