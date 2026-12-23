use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use cider_core::{GrabStatus, GrabTargetKind, ReleaseType};
use cider_download::{
    ClientEndpoint, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FinishedOutput, NetworkSession, QueueItem,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{ArtistUpdate, NewAlbum, NewTrack, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::file_grab_link::{FileTable, file_grab_links};
use cider_test_support::mocks::tv_newznab_mock;
use tempfile::TempDir;

use crate::acquire::import_loop::ImportLeg as _;
use crate::acquire::test_support::no_throttle;
use crate::music::test::ALBUM_RG;

use super::super::{MusicCollaborators, music_search_once};
use super::{
    MusicTorrent, RELEASE_MAGNET, RELEASE_TITLE, grabbed_track_rows, numbered_flacs, qbit_router,
    quiet_collaborators, seed_album_under, seed_artist_album_tracks, seed_download_client,
    seed_indexer, serve_music_torrents,
};

// Acceptance: a tick with a fake indexer returning a release matching a
// monitored, file-less album → exactly one grab fires, the release is pushed
// to the download client, and every track of the album gets a Grabbed
// track-history row (the grab's per-track record; the album's open
// grab_history row is the no-double-grab gate).
#[tokio::test]
async fn tick_grabs_a_wanted_album_and_records_the_grab_gate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(1, metrics.considered, "one wanted album considered");
    assert_eq!(1, metrics.grabbed, "exactly one grab fired");
    assert_eq!(0, metrics.errored, "no errors");
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
    assert_eq!(
        Some(RELEASE_TITLE.to_owned()),
        client.last_enqueued_title(),
        "the album grab carries the release title to the client",
    );
    for track_id in &track_ids {
        assert_eq!(
            1,
            grabbed_track_rows(&storage, *track_id).await,
            "every track of the album carries one Grabbed row",
        );
    }
    storage.close().await;
}

// The client took the release and its open grab row gates the album, so it
// is a grab: a per-track record that could not be written gates nothing and
// must not report the grab failed, nor back the album off.
#[tokio::test]
async fn a_grab_whose_per_track_records_fail_is_still_a_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    cider_test_support::fault::fail_inserts(&storage, "track_history").await;

    let metrics = music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(10_000)
    })
    .await;
    let open = storage
        .grab_history()
        .has_open_grab(GrabTargetKind::Album, album_id)
        .await
        .expect("the open grab reads");

    assert_eq!(
        (1, 0, 1, true),
        (
            metrics.grabbed,
            metrics.errored,
            client.enqueued_count(),
            open
        ),
        "the enqueued, recorded grab counts as grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let titles = ["Track 1".to_owned(), "Track 2".to_owned()];
    seed_album_under(
        &storage,
        &lib.path().to_string_lossy(),
        "Pink Floyd",
        "Animals",
        &titles,
        Some(at(100)),
    )
    .await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join(RELEASE_TITLE);
    for (number, title) in (1..).zip(&titles) {
        crate::music::test::write_flac(
            &release.join(format!("{number:02} {title}.flac")),
            number,
            title,
            ALBUM_RG,
        );
    }
    // The fake hands its first enqueue the handle `hash-1`; a music import
    // tick lands after the client took the release and before the grab
    // records it.
    let client = FakeDownloadClient::new();
    client.add_completed("hash-1", RELEASE_TITLE, release);
    let collaborators = quiet_collaborators(&storage);
    let (tick_collaborators, tick_client) = (Arc::clone(&collaborators), client.clone());
    client.after_enqueue(move || {
        let (collaborators, client) = (Arc::clone(&tick_collaborators), tick_client.clone());
        async move {
            import_tick(&collaborators, &client).await;
        }
    });

    let metrics = music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(10_000)
    })
    .await;
    assert_eq!(1, metrics.grabbed, "the tick grabs the release once");
    import_tick(&collaborators, &client).await;
    let grab = storage
        .grab_history()
        .by_external_id("hash-1")
        .await
        .expect("grab lookup")
        .expect("grab row");

    assert_eq!(
        (vec![Some(grab.id); 2], GrabStatus::Imported),
        (
            file_grab_links(&storage, FileTable::Track)
                .await
                .into_iter()
                .map(|link| link.grab_id)
                .collect(),
            grab.status,
        ),
    );
    storage.close().await;
}

async fn import_tick(collaborators: &Arc<MusicCollaborators>, client: &FakeDownloadClient) {
    collaborators
        .import_client(
            1,
            client,
            &mut crate::music::import::progress::ZeroProgressTracker::default(),
        )
        .await
        .expect("import tick");
}

// A release seen on the indexer that parses to no quality
// tier is dropped before becoming a grab candidate, but is reported as
// `unmatched` (not silently discarded) so a parser gap is diagnosable —
// mirroring the TV loop's test.
#[tokio::test]
async fn tick_reports_an_unparseable_release_as_unmatched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    // No codec / source / resolution tokens, and the mock reports a non-music
    // release category, so no audio-category rescue applies: the release
    // scores no tier and cannot become a grab candidate.
    let indexer = tv_newznab_mock(
        "Pink Floyd Animals bootleg no quality tokens",
        RELEASE_MAGNET,
    )
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(1, metrics.considered, "the wanted album is considered");
    assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
    assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
    assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
    assert_eq!(0, client.enqueued_count(), "nothing is enqueued");
    storage.close().await;
}

#[derive(Clone)]
struct UnmonitorsArtistOnEnqueue {
    inner: FakeDownloadClient,
    storage: Storage,
    artist_id: i64,
}

#[async_trait]
impl DownloadClient for UnmonitorsArtistOnEnqueue {
    fn id(&self) -> DownloadClientId {
        self.inner.id()
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn endpoint(&self) -> ClientEndpoint {
        self.inner.endpoint()
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        let handle = self.inner.enqueue(request).await;
        self.storage
            .artists()
            .update(
                self.artist_id,
                &ArtistUpdate {
                    monitored: Some(false),
                    ..ArtistUpdate::default()
                },
            )
            .await
            .expect("the operator unmonitors the artist");
        handle
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        self.inner.queue().await
    }

    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.inner.pause(handle).await
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.inner.resume(handle).await
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        self.inner.remove(handle, delete_files).await
    }

    async fn finished_output(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        self.inner.finished_output(handle).await
    }

    async fn health(&self) -> Result<(), DownloadError> {
        self.inner.health().await
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        self.inner.default_save_path().await
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

// The loop plans all of an artist's albums before searching the first, so an
// operator who unmonitors the artist mid-backfill must still stop every grab
// the tick has not made yet — not only the albums of artists it has not
// reached.
#[tokio::test]
async fn unmonitoring_an_artist_mid_tick_stops_its_remaining_grabs() {
    const MEDDLE_RG: &str = "a1b2c3d4-0000-4000-8000-000000000002";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _animals_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
    let meddle = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(cider_core::MbId::try_from(MEDDLE_RG).expect("rg mbid")),
            title: "Meddle".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("second album");
    storage
        .tracks()
        .create(&NewTrack {
            album_id: meddle.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Echoes".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("second album track");
    seed_download_client(&storage).await;
    // Each album has a correctly named release of its own, so what stops the
    // second grab is the unmonitor — not the release-identity rule refusing
    // the first album's release for the second.
    let fixture = serve_music_torrents(&[
        MusicTorrent {
            slug: "animals",
            title: RELEASE_TITLE,
            seeders: 80,
            files: numbered_flacs(&["Track 1"]),
        },
        MusicTorrent {
            slug: "meddle",
            title: "Pink Floyd - Meddle (1971) [FLAC]",
            seeders: 80,
            files: numbered_flacs(&["Echoes"]),
        },
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let fake = FakeDownloadClient::new();
    let client = UnmonitorsArtistOnEnqueue {
        inner: fake.clone(),
        storage: storage.clone(),
        artist_id,
    };

    let routed = qbit_router(&client);
    let metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        1, metrics.grabbed,
        "only the album grabbed before the unmonitor landed is grabbed",
    );
    assert_eq!(
        1,
        fake.enqueued_count(),
        "nothing is enqueued after the unmonitor"
    );
    storage.close().await;
}
