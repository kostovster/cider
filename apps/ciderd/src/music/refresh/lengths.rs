use std::collections::HashSet;

use cider_core::MbId;
use cider_metadata::{MetadataError, MusicMetadataProviderCore};
use cider_storage::Storage;

// Each a MusicBrainz request, so a tick spends at most a minute of the one
// request a second it shares with the re-check and the population.
const LOOKUPS_PER_TICK: usize = 60;

/// The recordings the provider knows no length for, asked again only after a
/// restart.
#[derive(Debug, Default)]
pub struct UnknownLengths(HashSet<MbId>);

impl UnknownLengths {
    /// Give the tracks of monitored albums that store no length their
    /// recording's, asking a bounded number of recordings a call; a failure is
    /// logged and leaves the rest for the next call.
    pub async fn fill_missing(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
    ) {
        match storage.tracks().recordings_without_length().await {
            Ok(recordings) => {
                let due: Vec<MbId> = recordings
                    .into_iter()
                    .filter(|recording| !self.0.contains(recording))
                    .take(LOOKUPS_PER_TICK)
                    .collect();
                self.fill(storage, provider, &due).await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "music track lengths could not list the tracks with no length");
            }
        }
    }

    async fn fill(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        due: &[MbId],
    ) {
        let mut tally = FillTally::default();
        for recording in due {
            tally.asked += 1;
            match self.look_up(storage, provider, recording).await {
                Lookup::Filled(tracks) => tally.tracks_filled += tracks,
                Lookup::Unknown => tally.unknown += 1,
                Lookup::Failed => break,
            }
        }
        if 0 < tally.asked {
            tracing::info!(
                asked = tally.asked,
                tracks_filled = tally.tracks_filled,
                unknown = tally.unknown,
                due = due.len(),
                "music track lengths filled from recordings",
            );
        }
    }

    async fn look_up(
        &mut self,
        storage: &Storage,
        provider: &dyn MusicMetadataProviderCore,
        recording: &MbId,
    ) -> Lookup {
        match provider.recording_length(recording).await {
            Ok(Some(length_ms)) => match storage
                .tracks()
                .fill_recording_length(recording, length_ms)
                .await
            {
                Ok(tracks) => Lookup::Filled(tracks),
                Err(err) => {
                    tracing::warn!(recording = recording.as_str(), error = %err, "music track lengths could not store a recording's length; retrying next tick");
                    Lookup::Failed
                }
            },
            Ok(None) | Err(MetadataError::NotFound) => {
                self.0.insert(recording.clone());
                Lookup::Unknown
            }
            Err(err) => {
                tracing::warn!(recording = recording.as_str(), error = %err, "music track lengths could not look up a recording; retrying next tick");
                Lookup::Failed
            }
        }
    }
}

#[derive(Debug, Default)]
struct FillTally {
    asked: usize,
    tracks_filled: u64,
    unknown: usize,
}

enum Lookup {
    Filled(u64),
    Unknown,
    Failed,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::{MbId, TrackMetadata};
    use cider_events::NoopLibraryPublisher;
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{NewTrack, Storage};
    use cider_test_support::fake_music_metadata::MusicCall;
    use cider_test_support::{FakeFailure, FakeMusicMetadataProvider};

    use super::super::test::seed_artist;
    use super::{LOOKUPS_PER_TICK, UnknownLengths};

    const ALBUM: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
    const OTHER_ALBUM: &str = "a1b2c3d4-0000-4000-8000-000000000002";
    const RECORDING: &str = "11111111-1111-4111-8111-000000000001";
    const OTHER_RECORDING: &str = "11111111-1111-4111-8111-000000000002";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("mbid")
    }

    fn recording(n: usize) -> MbId {
        mbid(&format!("33333333-3333-4333-8333-{n:012}"))
    }

    async fn seed_track(
        storage: &Storage,
        album_id: i64,
        number: u16,
        recording: &MbId,
        duration_ms: Option<i64>,
    ) {
        storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: Some(recording.clone()),
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms,
            })
            .await
            .expect("track");
    }

    async fn lengths(storage: &Storage, album_id: i64) -> Vec<Option<i64>> {
        storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("the tracks read")
            .into_iter()
            .map(|track| track.duration_ms)
            .collect()
    }

    #[tokio::test]
    async fn a_track_the_tracklist_gives_no_length_takes_its_recordings() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(ALBUM, true)]).await;
        let listed = |number: u16, recording: &str, duration_ms| TrackMetadata {
            mb_id: Some(mbid(recording)),
            disc_number: 1,
            track_number: number,
            title: format!("Track {number}"),
            artist_credit: "Pink Floyd".to_owned(),
            duration_ms,
        };
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM),
                vec![
                    listed(1, RECORDING, None),
                    listed(2, OTHER_RECORDING, Some(200_000)),
                ],
            )
            .with_recording_length(&mbid(RECORDING), Some(250_000))
            .with_recording_length(&mbid(OTHER_RECORDING), Some(999_000));

        super::super::refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        UnknownLengths::default()
            .fill_missing(&storage, &provider)
            .await;

        assert_eq!(
            (vec![Some(250_000), Some(200_000)], 1),
            (
                lengths(&storage, albums[0]).await,
                provider.calls(MusicCall::RecordingLength),
            ),
            "the track the tracklist lists with no length takes its recording's; the listed \
             length stays and its recording is not asked",
        );
    }

    #[tokio::test]
    async fn a_track_the_walk_writes_takes_its_length_on_that_tick_ahead_of_older_ones() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(OTHER_ALBUM, true), (ALBUM, true)]).await;
        let mut provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM),
                vec![TrackMetadata {
                    mb_id: Some(mbid(RECORDING)),
                    disc_number: 1,
                    track_number: 1,
                    title: "Track 1".to_owned(),
                    artist_credit: "Pink Floyd".to_owned(),
                    duration_ms: None,
                }],
            )
            .with_recording_length(&mbid(RECORDING), Some(250_000));
        for n in 0..LOOKUPS_PER_TICK {
            let number = u16::try_from(n + 1).expect("a track number");
            seed_track(&storage, albums[0], number, &recording(n), None).await;
            provider = provider.with_recording_length(&recording(n), Some(200_000));
        }

        super::super::refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        UnknownLengths::default()
            .fill_missing(&storage, &provider)
            .await;

        assert_eq!(
            vec![Some(250_000)],
            lengths(&storage, albums[1]).await,
            "the track the walk just wrote takes its recording's length on that tick, \
             though as many older tracks as a tick asks wait for theirs",
        );
    }

    #[tokio::test]
    async fn a_stored_length_is_never_overwritten() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(ALBUM, true), (OTHER_ALBUM, true)]).await;
        seed_track(&storage, albums[0], 1, &mbid(RECORDING), Some(200_000)).await;
        seed_track(&storage, albums[1], 1, &mbid(RECORDING), None).await;
        let provider =
            FakeMusicMetadataProvider::new().with_recording_length(&mbid(RECORDING), Some(210_000));

        UnknownLengths::default()
            .fill_missing(&storage, &provider)
            .await;

        assert_eq!(
            (vec![Some(200_000)], vec![Some(210_000)]),
            (
                lengths(&storage, albums[0]).await,
                lengths(&storage, albums[1]).await,
            ),
            "the recording's length fills the track that had none and leaves the stored one",
        );
    }

    #[tokio::test]
    async fn a_recording_with_no_known_length_is_asked_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(ALBUM, true)]).await;
        seed_track(&storage, albums[0], 1, &mbid(RECORDING), None).await;
        seed_track(&storage, albums[0], 2, &mbid(OTHER_RECORDING), None).await;
        let provider =
            FakeMusicMetadataProvider::new().with_recording_length(&mbid(RECORDING), None);
        let mut unknown = UnknownLengths::default();

        unknown.fill_missing(&storage, &provider).await;
        unknown.fill_missing(&storage, &provider).await;

        assert_eq!(
            (vec![None, None], 2),
            (
                lengths(&storage, albums[0]).await,
                provider.calls(MusicCall::RecordingLength),
            ),
            "a recording with no length and an unknown recording are each asked on the first \
             tick only",
        );
    }

    #[tokio::test]
    async fn a_tick_asks_at_most_its_bound_and_the_rest_wait_for_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(ALBUM, true)]).await;
        let count = LOOKUPS_PER_TICK + 1;
        let mut provider = FakeMusicMetadataProvider::new();
        for n in 0..count {
            let number = u16::try_from(n + 1).expect("a track number");
            seed_track(&storage, albums[0], number, &recording(n), None).await;
            provider = provider.with_recording_length(&recording(n), Some(200_000));
        }
        let mut unknown = UnknownLengths::default();

        unknown.fill_missing(&storage, &provider).await;
        let first = provider.calls(MusicCall::RecordingLength);
        unknown.fill_missing(&storage, &provider).await;

        assert_eq!(
            (LOOKUPS_PER_TICK, count, vec![Some(200_000); count]),
            (
                first,
                provider.calls(MusicCall::RecordingLength),
                lengths(&storage, albums[0]).await,
            ),
            "the first tick asks its bound, the second the one left",
        );
    }

    #[tokio::test]
    async fn a_failed_lookup_ends_the_tick_and_is_asked_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let albums = seed_artist(&storage, &[(ALBUM, true)]).await;
        seed_track(&storage, albums[0], 1, &mbid(RECORDING), None).await;
        seed_track(&storage, albums[0], 2, &mbid(OTHER_RECORDING), None).await;
        let provider = FakeMusicMetadataProvider::new()
            .with_recording_length(&mbid(RECORDING), Some(210_000))
            .with_recording_length(&mbid(OTHER_RECORDING), Some(220_000))
            .failing_first(MusicCall::RecordingLength, FakeFailure::RateLimited, 1);
        let mut unknown = UnknownLengths::default();

        unknown.fill_missing(&storage, &provider).await;
        let after_failure = (
            provider.calls(MusicCall::RecordingLength),
            lengths(&storage, albums[0]).await,
        );
        unknown.fill_missing(&storage, &provider).await;

        assert_eq!(
            (
                (1, vec![None, None]),
                (3, vec![Some(210_000), Some(220_000)]),
            ),
            (
                after_failure,
                (
                    provider.calls(MusicCall::RecordingLength),
                    lengths(&storage, albums[0]).await,
                ),
            ),
            "the failed lookup ends its tick; the next tick asks both recordings",
        );
    }
}
