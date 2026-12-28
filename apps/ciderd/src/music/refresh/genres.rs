use std::collections::BTreeSet;
use std::path::Path;

use cider_core::{GenreSources, MediaType, VotedGenre, genres_of_songs, names_a_fine_genre};
use cider_events::LibraryPublisher;
use cider_import::ImportError;
use cider_import::music::parse;
use cider_storage::{DueGenres, Storage};

use crate::library_publisher::publish_changed;

// At most, a tick opens five songs for each.
const ALBUMS_PER_TICK: u32 = 300;

// Spread over the album, so that a bonus disc or a guest's track does not speak for all.
const SONGS_READ_AT_MOST: usize = 5;

/// How far through the library the pass that picks the albums' genres is.
#[derive(Debug, Default)]
pub struct GenrePicks {
    past: i64,
}

#[derive(Debug, Default)]
struct Tally {
    // Artists an album of whom shows other genres now.
    changed: BTreeSet<i64>,
    picked: usize,
    // Albums none of whose songs could be read.
    unread: usize,
}

impl GenrePicks {
    /// Pick the genres of a few hundred albums whose files or votes changed
    /// since their last pick, and tell `library` of each artist whose albums
    /// show others now. An album whose songs are needed and cannot be read stays
    /// due, and the next call goes on past it.
    pub async fn pick_due(&mut self, storage: &Storage, library: &dyn LibraryPublisher) {
        let due = match storage
            .albums()
            .genres_due(self.past, ALBUMS_PER_TICK)
            .await
        {
            Ok(due) => due,
            Err(err) => {
                tracing::warn!(error = %err, "music genres could not list the albums to pick them for");
                return;
            }
        };
        let mut tally = Tally::default();
        for album in &due {
            self.past = album.album_id;
            if let Err(err) = pick(storage, album, &mut tally).await {
                tracing::warn!(album_id = album.album_id, error = %err, "music genres could not be picked for an album; the next tick goes on past it");
                break;
            }
        }
        publish_changed(library, MediaType::Music, &tally.changed);
        if !due.is_empty() {
            tracing::info!(
                picked = tally.picked,
                artists_changed = tally.changed.len(),
                songs_unread = tally.unread,
                "music genres picked for the albums whose songs or votes changed",
            );
        }
    }
}

async fn pick(storage: &Storage, album: &DueGenres, tally: &mut Tally) -> Result<(), ImportError> {
    let songs = if names_a_fine_genre(&album.musicbrainz) {
        Some(Vec::new())
    } else {
        genres_in_songs(storage, album.album_id).await?
    };
    let Some(songs) = songs else {
        tally.unread += 1;
        return Ok(());
    };
    let picked = GenreSources {
        musicbrainz: album.musicbrainz.clone(),
        songs,
        artist: album.artist.clone(),
    }
    .pick();
    storage
        .albums()
        .record_genres(album, picked.as_ref())
        .await?;
    tally.picked += 1;
    if picked != album.picked {
        tally.changed.insert(album.artist_id);
    }
    Ok(())
}

// `None` when not one of the songs reads, as while their disk is away.
async fn genres_in_songs(
    storage: &Storage,
    album_id: i64,
) -> Result<Option<Vec<VotedGenre>>, ImportError> {
    let files = storage.track_files().by_album(album_id).await?;
    let step = files.len().div_ceil(SONGS_READ_AT_MOST).max(1);
    let mut read = Vec::new();
    for file in files.iter().step_by(step) {
        let tags = parse::read_tags(Path::new(&file.path)).await?;
        if tags.quality.is_some() {
            read.push(tags.genres);
        }
    }
    Ok((!read.is_empty()).then(|| genres_of_songs(&read)))
}

#[cfg(test)]
mod test;
