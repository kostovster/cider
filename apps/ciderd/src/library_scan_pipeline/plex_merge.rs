use std::collections::BTreeSet;
use std::sync::Arc;

use cider_core::MediaType;
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, HeldAlbum, PlexClient};
use cider_storage::{Storage, StorageError};
use jiff::{SignedDuration, Timestamp};

const MERGE_SITE: &str = "split_album_merge";

// Counted from an album's newest move. Plex scans the folder at its own pace after the refresh, so one ask can come before the split shows.
const ASKED_AFTER: [SignedDuration; 5] = [
    SignedDuration::from_mins(10),
    SignedDuration::from_hours(1),
    SignedDuration::from_hours(6),
    SignedDuration::from_hours(24),
    SignedDuration::from_hours(7 * 24),
];

// No pass is on record, so a start cannot tell which times the one before it took. An hour covers a restart and the review pass it cut short; asking about an album twice costs two requests, and an earlier time that no pass took stays lost.
const START_REACH: SignedDuration = SignedDuration::from_hours(1);

const ONE_SECOND: SignedDuration = SignedDuration::from_secs(1);

/// Asks Plex to merge the entries it shows split for each album moved into its
/// folder: 10 minutes, 1 hour, 6 hours, 1 day and 7 days after the album's
/// newest move.
pub struct SplitAlbumMerges {
    plex: Option<Arc<PlexClient>>,
    passed: Timestamp,
}

impl SplitAlbumMerges {
    /// The first pass asks about the times of the hour before `started`, when
    /// cider started, too.
    pub fn new(plex: Option<Arc<PlexClient>>, started: Timestamp) -> Self {
        Self {
            plex,
            passed: started - START_REACH,
        }
    }

    /// Ask about each album that came to one of its times since the pass
    /// before, once however many it came to. With no Plex client nothing is
    /// read or asked.
    ///
    /// # Errors
    /// The storage failure that kept the albums from being read; Plex is not
    /// asked then, and the next pass asks about them too.
    pub async fn pass(&mut self, storage: &Storage, now: Timestamp) -> Result<(), StorageError> {
        if let Some(plex) = &self.plex {
            let due = self.due(storage, now).await?;
            if !due.is_empty() {
                let albums = held_albums(storage, &due).await?;
                plex.merge_split_albums(&albums, DEFAULT_REFRESH_TIMEOUT, MERGE_SITE)
                    .await;
            }
            self.passed = now;
        }
        Ok(())
    }

    async fn due(&self, storage: &Storage, now: Timestamp) -> Result<Vec<i64>, StorageError> {
        let mut due = BTreeSet::new();
        for after in ASKED_AFTER {
            // A move is stored in whole seconds and both ends count, so the second the pass before ended in is not read again.
            let oldest = self.passed - after + ONE_SECOND;
            due.extend(
                storage
                    .activity_events()
                    .albums_last_moved_between(oldest, now - after)
                    .await?,
            );
        }
        Ok(due.into_iter().collect())
    }
}

/// The albums `ids` as Plex's entries are compared with them; one deleted since
/// is left out.
///
/// # Errors
/// [`StorageError`] when they cannot be read.
pub async fn held_albums(storage: &Storage, ids: &[i64]) -> Result<Vec<HeldAlbum>, StorageError> {
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut titles = storage.albums().titles_for(ids).await?;
    let mut albums = Vec::with_capacity(ids.len());
    for id in ids {
        // An album deleted since the read takes its events with it.
        if let Some(album) = titles.remove(id) {
            let files = storage.track_files().own_file_paths(*id).await?;
            albums.push(HeldAlbum::new(album.title, album.artist, &files, &roots));
        }
    }
    Ok(albums)
}

#[cfg(test)]
mod test;
