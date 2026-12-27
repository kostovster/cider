use std::collections::{BTreeSet, HashMap};

use cider_core::{AlbumEdition, MbId, Track, TrackMetadata};
use cider_import::ImportError;
use cider_metadata::{MetadataError, MusicMetadataProviderCore};
use cider_storage::Storage;
use jiff::Timestamp;

use super::asked::{Asked, Reply};

// An album takes one or two MusicBrainz requests and a recording one, so a tick,
// which asks either albums or recordings, spends about a minute at most of the
// one request a second it shares with the re-check and the population.
const ALBUMS_PER_TICK: usize = 25;
const RECORDINGS_PER_TICK: usize = 60;

/// The compilations, and the recordings their tracklists lacked, asked for their
/// artists since the start.
#[derive(Debug, Default)]
pub struct AskedCredits {
    albums: Asked<i64>,
    recordings: Asked<MbId>,
}

impl AskedCredits {
    /// Give the compilations' tracks that hold a file and store no credit the
    /// credit their edition lists, and, once no such album is due at `now`, the
    /// one their recording has; a call asks a bounded number, and a failure is
    /// logged and leaves the rest for the next.
    pub async fn fill_missing(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        now: Timestamp,
    ) {
        match storage.tracks().uncredited_compilation_tracks().await {
            Ok(tracks) => {
                let albums: BTreeSet<i64> = tracks
                    .iter()
                    .map(|track| track.album_id)
                    .filter(|album_id| self.albums.is_due(album_id, now))
                    .collect();
                let tally = if albums.is_empty() {
                    self.ask_recordings(storage, provider, &tracks, now).await
                } else {
                    self.ask_albums(storage, provider, &albums, now).await
                };
                if 0 < tally.asked {
                    tracing::info!(
                        asked = tally.asked,
                        tracks_credited = tally.credited,
                        uncredited = tracks.len(),
                        "music track credits read for the compilations' files",
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "music track credits could not list the tracks without one");
            }
        }
    }

    async fn ask_albums(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        due: &BTreeSet<i64>,
        now: Timestamp,
    ) -> Tally {
        let mut tally = Tally::default();
        for album_id in due.iter().take(ALBUMS_PER_TICK) {
            let answer = credit_album(storage, provider, *album_id).await;
            let reply = tally.count(answer, &format!("album {album_id}"));
            if !self.albums.goes_on_after(reply, *album_id, now) {
                break;
            }
        }
        tally
    }

    async fn ask_recordings(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        tracks: &[Track],
        now: Timestamp,
    ) -> Tally {
        let mut tally = Tally::default();
        let due: BTreeSet<&MbId> = tracks
            .iter()
            .filter_map(|track| track.mb_id.as_ref())
            .filter(|recording| self.recordings.is_due(recording, now))
            .collect();
        for recording in due.into_iter().take(RECORDINGS_PER_TICK) {
            let answer = credit_recording(storage, provider, recording).await;
            let reply = tally.count(answer, &format!("recording {}", recording.as_str()));
            if !self.recordings.goes_on_after(reply, recording.clone(), now) {
                break;
            }
        }
        tally
    }
}

#[derive(Debug, Default)]
struct Tally {
    asked: usize,
    credited: u64,
}

impl Tally {
    fn count(&mut self, answer: Result<u64, ImportError>, asked_for: &str) -> Reply {
        self.asked += 1;
        match answer {
            Ok(credited) => {
                self.credited += credited;
                Reply::Answered
            }
            // The provider would refuse again until its own data changes.
            Err(ImportError::Metadata(err)) if !err.is_retryable() => {
                tracing::info!(asked_for, error = %err, "music track credits: the provider lists none; it is asked again after a restart");
                Reply::Answered
            }
            Err(ImportError::Metadata(err @ MetadataError::RateLimited)) => {
                tracing::warn!(asked_for, error = %err, "music track credits could not be read; retrying next tick");
                Reply::Busy
            }
            Err(err) => {
                tracing::warn!(asked_for, error = %err, "music track credits could not be read; set aside, to be asked again in an hour, or later after each further failure");
                Reply::Failed
            }
        }
    }
}

async fn credit_recording(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    recording: &MbId,
) -> Result<u64, ImportError> {
    match provider
        .recording_credit(recording)
        .await
        .map_err(ImportError::Metadata)?
    {
        Some(credit) => storage
            .tracks()
            .fill_recording_credit(recording, &credit)
            .await
            .map_err(ImportError::from),
        None => Ok(0),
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
                    cider_core::known_credit(&entry.artist_credit)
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
