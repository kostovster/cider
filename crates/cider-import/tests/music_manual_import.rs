// The shared fake download client serves one queue item whose content path sits in a tempdir standing in for the client's download directory, so the confinement, the token check and the landing run against a real `Storage` and real files.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use jiff::Timestamp;
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use cider_core::{GrabStatus, MediaType, QualityTier, ReleaseType, TrackHistoryKind};
use cider_download::QueueState;
use cider_import::music::rejudge::{self, RejudgeSources, RejudgeSummary};
use cider_import::music::{
    DownloadFile, FileMapping, FoundBy, MappedFile, MappedImport, MappedOutcome,
    MusicImportPipeline, Placement, RefusalReason,
};
use cider_import::{AdoptionLock, ImportError};
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{GrabbedBy, NewGrab, NewTrackFile, Storage};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeDownloadClient, FakeMusicMetadataProvider};

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec,
};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const HANDLE: &str = "hash-refused";

// The download `HANDLE`, its content in `root`, which is also the client's
// download directory.
fn fake_client(root: &Path, content_path: PathBuf) -> FakeDownloadClient {
    let client = FakeDownloadClient::completed_with_base(
        HANDLE,
        "Animals",
        root.to_path_buf(),
        content_path,
    );
    client.set_default_save_path(root.to_path_buf());
    client
}

async fn seed_artist(storage: &Storage, root: &Path, name: &str) -> i64 {
    music::seed_artist(
        storage,
        ArtistSpec {
            root,
            profile: Profile::Own(quality_profile(
                "Lossless",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )),
            metadata: MetadataProfile::FirstListed,
            name,
            sort_name: name,
            mb_id: None,
        },
    )
    .await
}

struct Library {
    storage: Storage,
    album_id: i64,
    tracks: Vec<i64>,
    other_track: i64,
    grab_id: i64,
    root: TempDir,
    _db: TempDir,
}

async fn library() -> Library {
    let TestStorage { storage, dir: db } = storage().await;
    let root = TempDir::new().expect("library root");
    let artist_id = seed_artist(&storage, root.path(), "Pink Floyd").await;
    let mut seeded = Vec::new();
    for (album_title, track_titles) in [
        ("Animals", &["Pigs on the Wing 1", "Dogs"][..]),
        ("Meddle", &["One of These Days"][..]),
    ] {
        let tracks: Vec<TrackSpec<'_>> = (1..)
            .zip(track_titles)
            .map(|(number, title)| TrackSpec {
                disc: 1,
                number,
                title,
                length_ms: Some(200_000),
                recording: None,
            })
            .collect();
        seeded.push(
            music::seed_album(
                &storage,
                artist_id,
                &AlbumSpec {
                    title: album_title,
                    mb_id: None,
                    release_type: ReleaseType::Album,
                    released_at: Some("1977-01-01T00:00:00Z".parse::<Timestamp>().unwrap()),
                    monitored: true,
                    tracks: &tracks,
                },
            )
            .await,
        );
    }
    let album_ids: Vec<i64> = seeded.iter().map(|album| album.album.id).collect();
    let mut tracks: Vec<i64> = seeded
        .iter()
        .flat_map(|album| album.tracks.iter().map(|track| track.id))
        .collect();
    let grab_id = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: "rid-refused".to_owned(),
            title: "Pink Floyd - Animals (Instrumentals)".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some(HANDLE.to_owned()),
            target: None,
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Album,
                id: album_ids[0],
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Failed,
            grabbed_at: 10,
        })
        .await
        .expect("grab")
        .id;
    let other_track = tracks.pop().expect("the other album's track");
    Library {
        storage,
        album_id: album_ids[0],
        tracks,
        other_track,
        grab_id,
        root,
        _db: db,
    }
}

fn write_flac(path: &Path, track: u32, title: &str, stream: &[u8]) {
    media_files::write_tagged(
        path,
        stream,
        TagType::VorbisComments,
        &AudioTags {
            track: Some(track),
            title: Some(title),
            artist: Some("Pink Floyd"),
            album: Some("Animals"),
            ..AudioTags::default()
        },
    );
}

fn refused_download() -> (TempDir, PathBuf) {
    let downloads = TempDir::new().expect("downloads dir");
    let folder = downloads.path().join("Animals (Instrumentals)");
    write_flac(
        &folder.join("CD1/01 Pigs on the Wing 1.flac"),
        1,
        "Pigs on the Wing 1",
        &media_files::bare_flac(),
    );
    write_flac(
        &folder.join("CD1/02 Dogs (Instrumental).flac"),
        2,
        "Dogs (Instrumental)",
        &media_files::bare_flac(),
    );
    std::fs::write(folder.join("cover.jpg"), b"jpeg").expect("cover");
    let outside = downloads.path().join("elsewhere.flac");
    write_flac(&outside, 3, "Elsewhere", &media_files::bare_flac());
    std::os::unix::fs::symlink(&outside, folder.join("CD1/03 Elsewhere.flac")).expect("symlink");
    let outside_folder = downloads.path().join("Elsewhere");
    write_flac(
        &outside_folder.join("04 Further.flac"),
        4,
        "Further",
        &media_files::bare_flac(),
    );
    std::os::unix::fs::symlink(&outside_folder, folder.join("CD2")).expect("symlinked folder");
    (downloads, folder)
}

fn completed(import: MappedImport) -> Vec<MappedFile> {
    assert!(
        import.failure.is_none(),
        "the import failed part way: {:?}",
        import.failure
    );
    import.files
}

fn mapping(file: &DownloadFile, track_id: i64) -> FileMapping {
    FileMapping {
        index: file.index,
        token: file.token.clone(),
        track_id,
    }
}

#[tokio::test]
async fn a_download_lists_its_audio_files_with_the_matchers_proposal_or_refusal() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());

    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");

    let listed: Vec<_> = files
        .iter()
        .map(|file| {
            (
                file.index,
                file.name.clone(),
                file.title.clone(),
                file.disc,
                file.track,
                file.placement,
            )
        })
        .collect();
    assert_eq!(
        vec![
            (
                0,
                "CD1/01 Pigs on the Wing 1.flac".to_owned(),
                Some("Pigs on the Wing 1".to_owned()),
                1,
                Some(1),
                Placement::Fills {
                    track_id: lib.tracks[0],
                    by: FoundBy::Number,
                },
            ),
            (
                1,
                "CD1/02 Dogs (Instrumental).flac".to_owned(),
                Some("Dogs (Instrumental)".to_owned()),
                1,
                Some(2),
                Placement::Unplaced(RefusalReason::TitleDisagrees),
            ),
        ],
        listed,
        "only the download's own regular audio files are listed, by their path in it, \
         never a symlinked file or a file in a symlinked folder, the matched one with its \
         track proposed and the refused one with why",
    );
    assert_ne!(
        files[0].token, files[1].token,
        "each file carries its own token"
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_mapped_refused_file_lands_at_its_tracks_destination_linked_to_the_grab() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[1], lib.tracks[1])],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    let stored: Vec<_> = lib
        .storage
        .track_files()
        .by_track(lib.tracks[1])
        .await
        .expect("track files")
        .into_iter()
        .map(|file| (file.path, file.grab_id))
        .collect();
    let destination = cider_import::album_destination_dir(
        lib.root.path(),
        "Pink Floyd",
        "Animals",
        Some(1977),
        false,
        None,
    )
    .join("02 - Dogs.flac");
    let history: Vec<TrackHistoryKind> = lib
        .storage
        .track_history()
        .by_track(lib.tracks[1])
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect();
    assert_eq!(
        (
            vec![MappedFile {
                index: 1,
                track_id: lib.tracks[1],
                outcome: MappedOutcome::Imported,
            }],
            vec![(destination.display().to_string(), Some(lib.grab_id))],
            true,
            vec![TrackHistoryKind::Imported],
        ),
        (mapped, stored, destination.is_file(), history),
        "the file lands at the track's own destination, recorded against the grab with \
         an Imported history row",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_track_that_already_holds_a_file_keeps_it() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");
    lib.storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: lib.tracks[1],
            path: "/music/Pink Floyd/Animals (1977)/02 - Dogs.flac".to_owned(),
            size_bytes: 7,
            quality: None,
            parsed: None,
            imported_at: at(100),
            grab_id: None,
        })
        .await
        .expect("an existing file");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[1], lib.tracks[1])],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    let kept: Vec<String> = lib
        .storage
        .track_files()
        .by_track(lib.tracks[1])
        .await
        .expect("track files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        (
            MappedOutcome::Occupied,
            vec!["/music/Pink Floyd/Animals (1977)/02 - Dogs.flac".to_owned()],
        ),
        (mapped[0].outcome, kept),
        "an occupied track is a per-file conflict and keeps its own file",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_destination_holding_other_bytes_is_a_conflict_never_overwritten() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");
    let destination = cider_import::album_destination_dir(
        lib.root.path(),
        "Pink Floyd",
        "Animals",
        Some(1977),
        false,
        None,
    )
    .join("02 - Dogs.flac");
    std::fs::create_dir_all(destination.parent().expect("album dir")).expect("mkdir");
    std::fs::write(&destination, b"someone else's bytes").expect("an unrecorded file");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[1], lib.tracks[1])],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    assert_eq!(
        (MappedOutcome::Conflict, b"someone else's bytes".to_vec()),
        (
            mapped[0].outcome,
            std::fs::read(&destination).expect("destination")
        ),
        "a destination with other bytes is reported and left as it was",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_file_changed_since_its_listing_is_refused_and_nothing_lands() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder.clone());
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");
    std::fs::write(folder.join("CD1/01 Pigs on the Wing 1.flac"), b"grown").expect("replace");

    let changed = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[
                mapping(&files[1], lib.tracks[1]),
                mapping(&files[0], lib.tracks[0]),
            ],
            at(500),
        )
        .await;
    let forged = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[FileMapping {
                index: 7,
                token: files[1].token.clone(),
                track_id: lib.tracks[1],
            }],
            at(500),
        )
        .await;

    assert_eq!(
        (true, true, std::collections::HashSet::<i64>::new()),
        (
            matches!(changed, Err(ImportError::DownloadFilesChanged { .. })),
            matches!(forged, Err(ImportError::DownloadFilesChanged { .. })),
            lib.storage
                .track_files()
                .track_ids_with_files(&lib.tracks)
                .await
                .expect("files"),
        ),
        "a resized file or an index the listing never had refuses the whole import \
         before any file lands",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_mapping_naming_another_albums_track_or_a_file_twice_is_invalid() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");

    let mut invalid = Vec::new();
    for mappings in [
        Vec::new(),
        vec![mapping(&files[1], lib.other_track)],
        vec![
            mapping(&files[1], lib.tracks[1]),
            mapping(&files[1], lib.tracks[0]),
        ],
        vec![
            mapping(&files[0], lib.tracks[1]),
            mapping(&files[1], lib.tracks[1]),
        ],
    ] {
        let result = pipeline
            .import_mapped(
                &client,
                HANDLE,
                lib.album_id,
                Some(lib.grab_id),
                &mappings,
                at(500),
            )
            .await;
        invalid.push(matches!(result, Err(ImportError::InvalidReference { .. })));
    }

    assert_eq!(
        vec![true; 4],
        invalid,
        "no mapping, another album's track, a file twice and a track twice are all refused",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_unconfined_symlinked_or_unfinished_download_is_refused() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let (bus, _dispatcher) = common::quiet_bus();
    let elsewhere = TempDir::new().expect("another directory");
    let outside = fake_client(elsewhere.path(), folder.clone());
    let link = downloads.path().join("Animals (link)");
    std::os::unix::fs::symlink(&folder, &link).expect("symlinked download");
    let linked = fake_client(downloads.path(), link);
    let root_itself = fake_client(downloads.path(), downloads.path().to_path_buf());
    let unfinished = fake_client(downloads.path(), folder.clone());
    unfinished.set_state(HANDLE, &QueueState::Downloading);

    let mut refused = Vec::new();
    for client in [&outside, &linked, &root_itself, &unfinished] {
        let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
        let result = pipeline.download_files(client, HANDLE, lib.album_id).await;
        refused.push(matches!(result, Err(ImportError::DownloadRefused { .. })));
    }

    assert_eq!(
        vec![true; 4],
        refused,
        "a download outside the client's directory, a symlinked download, the directory \
         itself and a download still in flight are refused",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_unknown_or_vanished_download_is_not_found() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder.clone());
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());

    let unknown = pipeline
        .download_files(&client, "hash-never", lib.album_id)
        .await;
    std::fs::remove_dir_all(&folder).expect("delete the download");
    let vanished = pipeline.download_files(&client, HANDLE, lib.album_id).await;

    assert_eq!(
        (true, true),
        (
            matches!(unknown, Err(ImportError::DownloadItemNotFound { .. })),
            matches!(vanished, Err(ImportError::DownloadItemNotFound { .. })),
        ),
        "a handle the client does not list and a download whose files are gone are not found",
    );
    lib.storage.close().await;
}

// Whether a track holds a file is read again for each landing.
#[tokio::test]
async fn a_track_that_gains_a_file_during_the_import_keeps_it() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER concurrent_landing AFTER INSERT ON track_files \
         WHEN NEW.track_id = {first} BEGIN \
         INSERT INTO track_files (track_id, path, size_bytes, imported_at) \
         VALUES ({second}, '/music/elsewhere/02 - Dogs.flac', 7, 400); END",
        first = lib.tracks[0],
        second = lib.tracks[1],
    )))
    .execute(lib.storage.pool().write())
    .await
    .expect("arm the concurrent landing");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[
                mapping(&files[0], lib.tracks[0]),
                mapping(&files[1], lib.tracks[1]),
            ],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    let kept: Vec<String> = lib
        .storage
        .track_files()
        .by_track(lib.tracks[1])
        .await
        .expect("track files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        (
            vec![MappedOutcome::Imported, MappedOutcome::Occupied],
            vec!["/music/elsewhere/02 - Dogs.flac".to_owned()],
        ),
        (
            mapped.iter().map(|file| file.outcome).collect::<Vec<_>>(),
            kept,
        ),
        "the track that gained a file mid-import keeps it and gets no second one",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_manual_import_lands_in_the_folder_the_album_already_uses() {
    use std::os::unix::fs::MetadataExt as _;

    let lib = library().await;
    let folder = lib.root.path().join("Pink Floyd/Animals [Remaster]");
    record_lasting_flac(&lib, lib.tracks[0], &folder.join("01 Pigs.flac"), 16).await;
    let (downloads, release) = lasting_download(16);
    let client = fake_client(downloads.path(), release.clone());
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[0], lib.tracks[1])],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    let landed = folder.join("02 - Dogs.flac");
    let inode = |path: &Path| std::fs::metadata(path).map(|meta| meta.ino()).ok();
    assert_eq!(
        (
            MappedOutcome::Imported,
            vec![landed.display().to_string()],
            true,
        ),
        (
            mapped[0].outcome,
            track_files::recorded(&lib.storage, lib.tracks[1]).await,
            inode(&landed) == inode(&release.join("02 Dogs.flac")),
        ),
        "the mapped file lands beside the album's other file under the scheme's name, \
         hardlinked to the download",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_manual_import_never_replaces_a_held_file() {
    let lib = library().await;
    let held = lib.root.path().join("Pink Floyd/Animals/02 Dogs.flac");
    record_lasting_flac(&lib, lib.tracks[1], &held, 16).await;
    let (downloads, release) = lasting_download(24);
    let client = fake_client(downloads.path(), release);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");

    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[0], lib.tracks[1])],
            at(500),
        )
        .await
        .map(completed)
        .expect("import");

    assert_eq!(
        (
            MappedOutcome::Occupied,
            vec![held.display().to_string()],
            true
        ),
        (
            mapped[0].outcome,
            track_files::recorded(&lib.storage, lib.tracks[1]).await,
            held.exists(),
        ),
        "a 24-bit copy of the held 16-bit file is mapped onto its track, which keeps its \
         own file",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_landing_that_fails_part_way_reports_the_files_landed_before_it() {
    let lib = library().await;
    let (downloads, folder) = refused_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("listing");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER failing_landing BEFORE INSERT ON track_files \
         WHEN NEW.track_id = {second} BEGIN SELECT RAISE(ABORT, 'injected fault'); END",
        second = lib.tracks[1],
    )))
    .execute(lib.storage.pool().write())
    .await
    .expect("arm the landing fault");

    let import = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[
                mapping(&files[0], lib.tracks[0]),
                mapping(&files[1], lib.tracks[1]),
            ],
            at(500),
        )
        .await
        .expect("an import that began landing");

    assert_eq!(
        (
            vec![MappedFile {
                index: 0,
                track_id: lib.tracks[0],
                outcome: MappedOutcome::Imported,
            }],
            true,
            std::collections::HashSet::from([lib.tracks[0]]),
        ),
        (
            import.files,
            import.failure.is_some(),
            lib.storage
                .track_files()
                .track_ids_with_files(&lib.tracks)
                .await
                .expect("files"),
        ),
        "the first file lands and is reported; the second landing's failure stops the import",
    );
    lib.storage.close().await;
}

const IN_THE_MODE_TRACKS: [&str; 18] = [
    "Railing, Part 2",
    "In + Out",
    "System Check",
    "Ghetto Celebrity",
    "Lucky Pressure",
    "Balanced Chaos",
    "Switchblade",
    "In Tune With the Sound",
    "Who Told You",
    "Heavy Rotation",
    "Staircase",
    "Mexican",
    "Dirty Beats",
    "Out of the Game",
    "Centre of the Storm",
    "Idi Banashapan",
    "Snapshot",
    "Play the Game",
];

struct InTheModeLibrary {
    storage: Storage,
    db: TempDir,
    album_id: i64,
    tracks: Vec<i64>,
}

async fn in_the_mode_library(root: &Path) -> InTheModeLibrary {
    let TestStorage { storage, dir: db } = storage().await;
    let artist_id = seed_artist(&storage, root, "Roni Size / Reprazent").await;
    let specs: Vec<TrackSpec<'_>> = (1_u16..)
        .zip(IN_THE_MODE_TRACKS)
        .map(|(number, title)| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: None,
            recording: None,
        })
        .collect();
    let SeededAlbum { album, tracks } = music::seed_album(
        &storage,
        artist_id,
        &AlbumSpec {
            title: "In the Møde",
            mb_id: None,
            release_type: ReleaseType::Album,
            released_at: Some("2000-10-09T00:00:00Z".parse::<Timestamp>().unwrap()),
            monitored: true,
            tracks: &specs,
        },
    )
    .await;
    for track in tracks.iter().filter(|track| track.track_number <= 16) {
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: format!(
                    "/music/Roni Size - Reprazent/In the Møde (2000)/{:02} - {}.flac",
                    track.track_number, track.title
                ),
                size_bytes: 7,
                quality: None,
                parsed: None,
                imported_at: at(100),
                grab_id: None,
            })
            .await
            .expect("the track's file");
    }
    InTheModeLibrary {
        storage,
        db,
        album_id: album.id,
        tracks: tracks.iter().map(|track| track.id).collect(),
    }
}

fn write_in_the_mode_flac(path: &Path, track: u32, title: &str) {
    media_files::write_tagged_flac(
        path,
        None,
        &AudioTags {
            track: Some(track),
            title: Some(title),
            artist: Some("Roni Size / Reprazent"),
            album: Some("In the Møde"),
            ..AudioTags::default()
        },
    );
}

fn in_the_mode_download() -> (TempDir, PathBuf) {
    let downloads = TempDir::new().expect("downloads dir");
    let folder = downloads.path().join("In the Møde");
    for (name, track, title) in [
        (
            "14 Roni Size & Reprazent - Centre of the Storm.flac",
            14,
            "Centre of the Storm",
        ),
        ("15 Roni Size & Reprazent - Snapshot.flac", 15, "Snapshot"),
        (
            "15 Roni Size & Reprazent - Snapshot_639292084871921332.flac",
            15,
            "Snapshot",
        ),
        (
            "16 Roni Size & Reprazent - Play the Game.flac",
            16,
            "Play the Game",
        ),
        (
            "16 Roni Size & Reprazent - Play the Game_639292084743223066.flac",
            16,
            "Play the Game",
        ),
        (
            "Roni Size + Reprazent - In the Møde - 15 - Snapshot.flac",
            15,
            "Snapshot",
        ),
        (
            "Roni Size + Reprazent - In the Møde - 16 - Play the Game.flac",
            16,
            "Play the Game",
        ),
    ] {
        write_in_the_mode_flac(&folder.join(name), track, title);
    }
    (downloads, folder)
}

#[tokio::test]
async fn several_copies_of_a_song_propose_the_first_by_file_name_for_the_track_its_title_names() {
    let root = TempDir::new().expect("library root");
    let InTheModeLibrary {
        storage,
        db: _db,
        album_id,
        tracks,
    } = in_the_mode_library(root.path()).await;
    let (downloads, folder) = in_the_mode_download();
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let files = pipeline
        .download_files(&client, HANDLE, album_id)
        .await
        .expect("listing");

    let placed: Vec<(&str, Placement)> = files
        .iter()
        .map(|file| (file.name.as_str(), file.placement))
        .collect();
    let centre_of_the_storm = tracks[14];
    let snapshot = tracks[16];
    let play_the_game = tracks[17];
    let by_title = |track_id| Placement::Fills {
        track_id,
        by: FoundBy::Title,
    };
    assert_eq!(
        vec![
            (
                "14 Roni Size & Reprazent - Centre of the Storm.flac",
                Placement::Keeps {
                    track_id: centre_of_the_storm
                },
            ),
            (
                "15 Roni Size & Reprazent - Snapshot.flac",
                by_title(snapshot)
            ),
            (
                "15 Roni Size & Reprazent - Snapshot_639292084871921332.flac",
                Placement::AlsoFits { track_id: snapshot },
            ),
            (
                "16 Roni Size & Reprazent - Play the Game.flac",
                by_title(play_the_game),
            ),
            (
                "16 Roni Size & Reprazent - Play the Game_639292084743223066.flac",
                Placement::AlsoFits {
                    track_id: play_the_game
                },
            ),
            (
                "Roni Size + Reprazent - In the Møde - 15 - Snapshot.flac",
                Placement::AlsoFits { track_id: snapshot },
            ),
            (
                "Roni Size + Reprazent - In the Møde - 16 - Play the Game.flac",
                Placement::AlsoFits {
                    track_id: play_the_game
                },
            ),
        ],
        placed,
        "Snapshot is proposed for track 17 and Play the Game for track 18 by title, each \
         through its first copy by file name and the other copies offered beside it; Centre of \
         the Storm names track 15, which keeps its file",
    );
    storage.close().await;
}

fn write_recorded_flac(path: &Path, track: u32, title: &str, recording: &str) {
    write_in_the_mode_flac(path, track, title);
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(track);
    tag.set_title(title.to_owned());
    tag.set_artist("Roni Size / Reprazent".to_owned());
    tag.set_album("In the Møde".to_owned());
    tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("tag flac");
}

#[tokio::test]
async fn a_file_its_recording_id_places_reads_by_title_only_when_its_title_agrees() {
    const SNAPSHOT_RECORDING: &str = "f9381d60-c2b6-45c6-b7b0-ef21bb5976b5";
    const PLAY_THE_GAME_RECORDING: &str = "edecee9c-9bec-4551-894d-b30690d001ad";
    let root = TempDir::new().expect("library root");
    let InTheModeLibrary {
        storage,
        db: _db,
        album_id,
        tracks,
    } = in_the_mode_library(root.path()).await;
    for (track_id, recording) in [
        (tracks[16], SNAPSHOT_RECORDING),
        (tracks[17], PLAY_THE_GAME_RECORDING),
    ] {
        sqlx::query("UPDATE tracks SET mb_id = ?1 WHERE id = ?2")
            .bind(recording)
            .bind(track_id)
            .execute(storage.pool().write())
            .await
            .expect("the track's recording id");
    }
    let downloads = TempDir::new().expect("downloads dir");
    let folder = downloads.path().join("In the Møde");
    write_recorded_flac(
        &folder.join("15 Snapshot.flac"),
        15,
        "Snapshot",
        SNAPSHOT_RECORDING,
    );
    write_recorded_flac(
        &folder.join("16 Demo.flac"),
        16,
        "Untitled Demo",
        PLAY_THE_GAME_RECORDING,
    );
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let files = pipeline
        .download_files(&client, HANDLE, album_id)
        .await
        .expect("listing");

    let placed: Vec<(&str, Placement)> = files
        .iter()
        .map(|file| (file.name.as_str(), file.placement))
        .collect();
    assert_eq!(
        vec![
            (
                "15 Snapshot.flac",
                Placement::Fills {
                    track_id: tracks[16],
                    by: FoundBy::Title,
                },
            ),
            (
                "16 Demo.flac",
                Placement::Fills {
                    track_id: tracks[17],
                    by: FoundBy::Recording,
                },
            ),
        ],
        placed,
        "a recording id places both files; the one whose title agrees reads by title, the other \
         by its recording id",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_file_landed_by_hand_once_the_length_rule_ran_is_never_rejudged() {
    let lib = library().await;
    sqlx::query("UPDATE grab_history SET matcher_version = 11 WHERE id = ?1")
        .bind(lib.grab_id)
        .execute(lib.storage.pool().write())
        .await
        .expect("a grab an older matcher judged");
    let downloads = TempDir::new().expect("downloads dir");
    let folder = downloads.path().join("Animals (Instrumentals)");
    let far = media_files::flac(Duration::from_secs(260), 16, 44_100).expect("a FLAC stream");
    write_flac(
        &folder.join("02 Dogs (Instrumental).flac"),
        2,
        "Dogs (Instrumental)",
        &far,
    );
    let client = fake_client(downloads.path(), folder);
    let (bus, _dispatcher) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&lib.storage, &bus, &[], AdoptionLock::default());
    let files = pipeline
        .download_files(&client, HANDLE, lib.album_id)
        .await
        .expect("the listing");
    let mapped = pipeline
        .import_mapped(
            &client,
            HANDLE,
            lib.album_id,
            Some(lib.grab_id),
            &[mapping(&files[0], lib.tracks[1])],
            Timestamp::now(),
        )
        .await
        .map(completed)
        .expect("the manual import");
    let landed = track_files::recorded(&lib.storage, lib.tracks[1]).await;
    let stopping = AtomicBool::new(false);

    let done = rejudge::run(
        &RejudgeSources {
            storage: &lib.storage,
            listings: &FakeMusicMetadataProvider::new(),
            fingerprints: None,
            stopping: &stopping,
        },
        &AdoptionLock::default(),
        &[],
        Timestamp::now(),
    )
    .await;

    assert_eq!(
        (1, 1, RejudgeSummary::default(), landed.clone()),
        (
            mapped.len(),
            landed.len(),
            done,
            track_files::recorded(&lib.storage, lib.tracks[1]).await,
        ),
        "a file the operator landed by hand, far from its track's length, from a grab an older \
         matcher judged stays on the track it was mapped to",
    );
    lib.storage.close().await;
}

fn write_lasting_flac(path: &Path, track: u32, title: &str, bits: u8) {
    let stream = media_files::flac(Duration::from_secs(200), bits, 44_100).expect("a FLAC stream");
    write_flac(path, track, title, &stream);
}

fn lasting_download(bits: u8) -> (TempDir, PathBuf) {
    let downloads = TempDir::new().expect("downloads dir");
    let folder = downloads.path().join("Animals [FLAC]");
    write_lasting_flac(&folder.join("02 Dogs.flac"), 2, "Dogs", bits);
    (downloads, folder)
}

async fn record_lasting_flac(lib: &Library, track_id: i64, path: &Path, bits: u8) {
    let number = if track_id == lib.tracks[0] { 1 } else { 2 };
    let title = if number == 1 {
        "Pigs on the Wing 1"
    } else {
        "Dogs"
    };
    write_lasting_flac(path, number, title, bits);
    track_files::record(&lib.storage, track_id, path, QualityTier::Flac).await;
}
