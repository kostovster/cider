use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use cider_api::music_routes::port::ArtistLibrary as _;
use cider_core::{MbId, MediaType, QualityTier, ReleaseType};
use cider_events::{LibraryChange, LibraryChangeAction};
use cider_import::ImportError;
use cider_search::AdapterCache;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewArtist, NewTrack, NewTrackFile, Storage};
use cider_test_support::media_files;

use super::{
    ALBUM_RG, ARTIST_MBID, collaborators_with, fake_provider, music_quality_profile, quiet_bus,
    write_flac, write_flac_stream, year_secs,
};
use crate::library_publisher::test::RecordingLibrary;

// For the wrong-album ignore case.
const OTHER_RG: &str = "11111111-1111-4111-8111-111111111111";

// The returned folder is not created; a test that needs it creates it.
async fn seed_rescan_album(
    storage: &Storage,
    root: &str,
    tracks: &[(u16, &str)],
) -> (i64, std::path::PathBuf) {
    let placement = Placement::seed(storage, root, music_quality_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(MbId::try_from(ARTIST_MBID).expect("artist mbid")),
            added_at: at(2),
            ..test_util::new_artist("Pink Floyd", placement, metadata)
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(MbId::try_from(ALBUM_RG).expect("rg mbid")),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(year_secs(1977))),
            monitored: true,
        })
        .await
        .expect("album");
    for (number, title) in tracks {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: *number,
                title: (*title).to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
    }
    let folder = cider_import::album_destination_dir(
        std::path::Path::new(root),
        "Pink Floyd",
        "Animals",
        Some(1977),
        false,
        None,
    );
    (album.id, folder)
}

async fn only_track(storage: &Storage, album_id: i64) -> cider_core::Track {
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("tracks")
        .into_iter()
        .next()
        .expect("one track")
}

#[tokio::test]
async fn rescan_adds_row_for_untracked_matching_file() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
    // A tagged file matching the album (release group) + track, no row yet.
    let file = folder.join("01 - Dogs.flac");
    write_flac(&file, 1, "Dogs", ALBUM_RG);

    let summary = cider_import::rescan_album(&storage, album_id, at(10_000))
        .await
        .expect("rescan");
    assert_eq!(1, summary.added, "the untracked matching file is added");
    let track = only_track(&storage, album_id).await;
    let files = storage
        .track_files()
        .by_track(track.id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "a row now backs the track");
    assert_eq!(
        file.to_string_lossy(),
        files[0].path,
        "the row points at the file in place (no move)",
    );
    assert!(file.exists(), "the audio file stays where it was");
    storage.close().await;
}

#[tokio::test]
async fn the_boot_recording_reports_each_artist_it_recorded_a_file_for_once() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks = [(1, "Pigs"), (2, "Dogs"), (3, "Sheep")];
    let (album_id, folder) = seed_rescan_album(&storage, &root, &tracks).await;
    let stream = media_files::flac(Duration::from_secs(200), 16, 44_100).expect("a stream");
    for (number, title) in tracks {
        write_flac_stream(
            &folder.join(format!("{number:02} - {title}.flac")),
            &stream,
            u32::from(number),
            title,
            ALBUM_RG,
        );
    }
    let held = only_track(&storage, album_id).await;
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: held.id,
            path: folder.join("01 - Pigs.flac").display().to_string(),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(100),
            grab_id: None,
        })
        .await
        .expect("record the first file");
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album read")
        .expect("the seeded album")
        .artist_id;
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(&storage, fake_provider(), bus, AdapterCache::default());
    let (first, second) = (RecordingLibrary::default(), RecordingLibrary::default());

    collaborators
        .record_unrecorded_files(&first, at(5_000))
        .await;
    collaborators
        .record_unrecorded_files(&second, at(6_000))
        .await;

    assert_eq!(
        (
            3,
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist_id,
            )],
            Vec::new(),
        ),
        (
            storage
                .track_files()
                .all_paths()
                .await
                .expect("paths")
                .len(),
            first.told(),
            second.told(),
        ),
        "two files recorded on one album tell open lists of its artist once, and a run that \
             records nothing tells them nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_boot_rejudge_reports_each_artist_it_changed_once() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Pigs")]).await;
    let path = folder.join("01 - Pigs.flac");
    let stream = media_files::flac(Duration::from_secs(230), 16, 44_100).expect("a stream");
    write_flac_stream(&path, &stream, 1, "Sheep", ALBUM_RG);
    let grab = storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Album,
                id: album_id,
            }),
            status: cider_core::GrabStatus::Imported,
            ..test_util::new_grab("animals", "Animals", 50)
        })
        .await
        .expect("grab");
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: only_track(&storage, album_id).await.id,
            path: path.display().to_string(),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(100),
            grab_id: Some(grab.id),
        })
        .await
        .expect("record the file");
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album read")
        .expect("the seeded album")
        .artist_id;
    let (bus, _disp) = quiet_bus();
    let provider = fake_provider()
        .with_release_group_listings(&MbId::try_from(ALBUM_RG).expect("rg mbid"), Vec::new());
    let collaborators = collaborators_with(&storage, provider, bus, AdapterCache::default());
    let (first, second) = (RecordingLibrary::default(), RecordingLibrary::default());
    let stopping = std::sync::atomic::AtomicBool::new(false);

    collaborators
        .rejudge_recorded_files(&first, None, &stopping, at(5_000))
        .await;
    collaborators
        .rejudge_recorded_files(&second, None, &stopping, at(6_000))
        .await;

    assert_eq!(
        (
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist_id,
            )],
            Vec::new(),
        ),
        (first.told(), second.told()),
        "a file set aside tells open lists of its artist once, and a run that changes \
             nothing tells them nothing",
    );
    storage.close().await;
}

// The scan's adoptions share the rescan's lock, so neither settles a copy
// the other is placing.
#[tokio::test]
async fn rescan_waits_for_a_running_scan_settle() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
    write_flac(&folder.join("01 - Dogs.flac"), 1, "Dogs", ALBUM_RG);
    let (bus, _disp) = quiet_bus();
    let collaborators = Arc::new(collaborators_with(
        &storage,
        fake_provider(),
        bus,
        AdapterCache::default(),
    ));
    let adoptions = collaborators.adoptions();
    let settling = adoptions.turn().await;

    let rescan = tokio::spawn({
        let collaborators = Arc::clone(&collaborators);
        async move { collaborators.refresh_album(album_id).await }
    });
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let waited = !rescan.is_finished();
    drop(settling);
    let refresh = rescan
        .await
        .expect("the rescan task joins")
        .expect("the rescan runs");

    assert_eq!(
        (true, 1),
        (waited, refresh.rescan.added),
        "the rescan waits for the turn the scan holds, then runs",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_ignores_file_matching_a_different_album() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
    // A file whose release-group tag names a DIFFERENT album → identity fails.
    let stray = folder.join("01 - Stray.flac");
    write_flac(&stray, 1, "Stray", OTHER_RG);

    let summary = cider_import::rescan_album(&storage, album_id, at(10_000))
        .await
        .expect("rescan");
    assert_eq!(0, summary.added, "a wrong-album file is not added");
    assert!(summary.ignored >= 1, "the stray file is ignored");
    let track = only_track(&storage, album_id).await;
    assert!(
        storage
            .track_files()
            .by_track(track.id)
            .await
            .expect("files")
            .is_empty(),
        "no row was added for the stray file",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_is_idempotent() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let lib = TempDir::new().expect("lib dir");
    let root = lib.path().to_string_lossy().into_owned();
    let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
    write_flac(&folder.join("01 - Dogs.flac"), 1, "Dogs", ALBUM_RG);

    let first = cider_import::rescan_album(&storage, album_id, at(10_000))
        .await
        .expect("first rescan");
    assert_eq!(1, first.added, "the first rescan adds the file");
    let second = cider_import::rescan_album(&storage, album_id, at(10_001))
        .await
        .expect("second rescan");
    assert_eq!(0, second.added, "the second rescan adds nothing");
    assert_eq!(0, second.pruned, "the second rescan prunes nothing");
    storage.close().await;
}

#[tokio::test]
async fn rescan_unknown_album_is_album_not_found() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let err = cider_import::rescan_album(&storage, 9999, at(10_000))
        .await
        .expect_err("unknown album");
    assert!(matches!(err, ImportError::AlbumNotFound { .. }));
    storage.close().await;
}
