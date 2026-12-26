//! One work the provider lists twice: two albums of one artist whose tracks
//! carry the same recordings become one, each pair on the adoption lock's turn.

use std::sync::Arc;

use cider_core::{Artist, MediaType};
use cider_events::{LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_import::music::{self, WorkMerge};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, LibraryNotifier};
use cider_search::AdapterCache;
use cider_storage::Storage;
use jiff::Timestamp;

const REFRESH_SITE: &str = "album_merge";

/// Merge the albums of every artist with a monitored album that are one work,
/// from the stored tracks alone, telling `library` of the artist and removing
/// what the album that went was downloading, then refresh the music libraries
/// once when a merge settled a file; a failure is logged and leaves the pair for
/// the next tick.
pub async fn merge_monitored(
    storage: &Storage,
    clients: &AdapterCache,
    adoptions: &AdoptionLock,
    notifiers: &[Arc<dyn LibraryNotifier>],
    library: &dyn LibraryPublisher,
    now: Timestamp,
) {
    let settled = match storage.artists().list_monitored().await {
        Ok(artists) => merge_artists(storage, clients, adoptions, &artists, library, now).await,
        Err(err) => {
            tracing::warn!(error = %err, "the album merge could not list the artists with a monitored album");
            false
        }
    };
    // Plex lists a deleted or moved file until it scans its folder again.
    if settled {
        cider_mediaserver::refresh_all(
            notifiers,
            MediaType::Music,
            DEFAULT_REFRESH_TIMEOUT,
            REFRESH_SITE,
        )
        .await;
    }
}

async fn merge_artists(
    storage: &Storage,
    clients: &AdapterCache,
    adoptions: &AdoptionLock,
    artists: &[Artist],
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> bool {
    let mut settled = false;
    for artist in artists {
        match storage.albums().one_work_pairs(artist.id).await {
            Ok(pairs) => {
                for pair in pairs {
                    let _turn = adoptions.turn().await;
                    let merge = music::merge_one_work(storage, pair, now).await;
                    settled |= report(artist.id, &merge);
                    if let Ok(WorkMerge::Merged { downloads, .. }) = merge {
                        cider_search::remove_left_downloads(storage, clients, downloads);
                        library.publish_library(LibraryChange::new(
                            MediaType::Music,
                            LibraryChangeAction::Changed,
                            artist.id,
                        ));
                    }
                }
            }
            Err(err) => {
                tracing::warn!(artist_id = artist.id, error = %err, "the album merge could not read the artist's albums");
            }
        }
    }
    settled
}

fn report(artist_id: i64, merge: &Result<WorkMerge, ImportError>) -> bool {
    match merge {
        Ok(WorkMerge::Merged {
            kept,
            removed,
            moved,
            deleted,
            replaced,
            downloads: _,
        }) => {
            tracing::info!(
                artist_id,
                kept,
                removed,
                moved,
                deleted,
                replaced,
                "two albums listing the same recordings became one"
            );
            0 < moved + deleted + replaced
        }
        Ok(WorkMerge::Distinct {
            kept,
            removed,
            path,
        }) => {
            tracing::info!(
                artist_id,
                kept,
                removed,
                path = %path,
                "two albums listing the same recordings stay apart: a file holds other content than its counterpart's"
            );
            false
        }
        Ok(WorkMerge::Changed) => false,
        Err(err) => {
            tracing::warn!(artist_id, error = %err, "two albums listing the same recordings could not be merged");
            false
        }
    }
}

#[cfg(test)]
mod test;
