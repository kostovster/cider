use std::collections::{HashMap, HashSet};

use cider_core::{AlbumEdition, Track, TrackMetadata};
use cider_import::ImportError;
use cider_metadata::MusicMetadataProviderCore;
use cider_storage::Storage;

// Each one or two MusicBrainz requests, so a tick spends about a minute at most
// of the one request a second it shares with the re-check and the population.
const ALBUMS_PER_TICK: usize = 25;

/// The compilations asked for their tracks' artists, asked again only after a
/// restart.
#[derive(Debug, Default)]
pub struct AskedCompilations(HashSet<i64>);

impl AskedCompilations {
    /// Give the tracks of the compilations that hold a file with no credit the
    /// credits their edition lists, asking a bounded number of albums a call; a
    /// failure is logged and leaves the rest for the next call.
    pub async fn fill_credits(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
    ) {
        match storage.tracks().compilations_without_credits().await {
            Ok(albums) => {
                let due: Vec<i64> = albums
                    .into_iter()
                    .filter(|album_id| !self.0.contains(album_id))
                    .take(ALBUMS_PER_TICK)
                    .collect();
                self.fill(storage, provider, &due).await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "music track credits could not list the compilations without them");
            }
        }
    }

    async fn fill(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        due: &[i64],
    ) {
        let mut asked = 0_usize;
        let mut credited = 0;
        for album_id in due {
            asked += 1;
            match credit_album(storage, provider, *album_id).await {
                Ok(tracks) => credited += tracks,
                // The provider answers the same again until its answer changes.
                Err(ImportError::Metadata(err)) if !err.is_retryable() => {
                    tracing::info!(album_id, error = %err, "music track credits found no tracklist of a compilation; it is asked again after a restart");
                }
                Err(err) => {
                    tracing::warn!(album_id, error = %err, "music track credits could not read a compilation's; retrying next tick");
                    break;
                }
            }
            self.0.insert(*album_id);
        }
        if 0 < asked {
            tracing::info!(
                asked,
                tracks_credited = credited,
                due = due.len(),
                "music track credits filled from the compilations' tracklists",
            );
        }
    }
}

async fn credit_album(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    album_id: i64,
) -> Result<u64, ImportError> {
    let listed = match storage.albums().edition(album_id).await? {
        Some(AlbumEdition::Release(release)) => provider.edition_tracks(&release).await,
        Some(AlbumEdition::Standard) => {
            match storage
                .albums()
                .by_id(album_id)
                .await?
                .and_then(|album| album.mb_id)
            {
                Some(release_group) => provider.album_tracks(&release_group).await,
                None => Ok(Vec::new()),
            }
        }
        // The album went since it was listed.
        None => Ok(Vec::new()),
    }
    .map_err(ImportError::Metadata)?;
    let stored = storage.tracks().by_album(album_id).await?;
    storage
        .tracks()
        .fill_artist_credits(album_id, &credits_of(&stored, &listed))
        .await
        .map_err(ImportError::from)
}

// A recording listed more than once speaks for a stored track by its listing at
// the track's own slot first.
fn credits_of(stored: &[Track], listed: &[TrackMetadata]) -> HashMap<i64, String> {
    stored
        .iter()
        .filter(|track| track.mb_id.is_some())
        .filter_map(|track| {
            let credits: Vec<(bool, &str)> = listed
                .iter()
                .filter(|entry| entry.mb_id == track.mb_id)
                .filter_map(|entry| {
                    entry
                        .known_credit()
                        .map(|credit| (is_at_slot_of(entry, track), credit))
                })
                .collect();
            credits
                .iter()
                .find(|(at_its_slot, _credit)| *at_its_slot)
                .or_else(|| credits.first())
                .map(|(_at_its_slot, credit)| (track.id, (*credit).to_owned()))
        })
        .collect()
}

fn is_at_slot_of(entry: &TrackMetadata, track: &Track) -> bool {
    (entry.disc_number, entry.track_number) == (track.disc_number, track.track_number)
}

#[cfg(test)]
mod test;
