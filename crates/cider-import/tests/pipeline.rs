// The shared fake download client serves a queue item pointing at a tempdir holding the media file, so the pipeline runs against a real `Storage` and a real `EventBus` without a live qBittorrent or indexer.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use wiremock::MockServer;

use cider_core::{
    GrabStatus, GrabTargetKind, MediaType, MovieFile, MovieHistoryKind, ProfileLanguage,
    QualityProfile, QualityTier, TmdbId,
};
use cider_events::{
    BusConfig, DeliveryOutcome, Event, EventBus, MediaImportConflict, SafeWebhookUrl, Subscriber,
};
use cider_import::pipeline::{ImportOutcome, ImportPipeline, MatchHint};
use cider_import::{AdoptionLock, ImportError};
use cider_storage::test_util::{self, TestStorage, at, movie_file, storage};
use cider_storage::{
    GrabTarget, GrabbedBy, MovieUpdate, NewGrab, NewMovie, NewMovieFile, NewQualityProfile,
    NewRootFolder, Storage,
};
use cider_test_support::{FakeDownloadClient, scan_fixture};

use self::common::conflicts;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

async fn seed_movie(storage: &Storage, root_path: &str, tmdb: u32, title: &str) -> i64 {
    seed_movie_running(storage, root_path, tmdb, title, None).await
}

async fn seed_movie_running(
    storage: &Storage,
    root_path: &str,
    tmdb: u32,
    title: &str,
    runtime_minutes: Option<u16>,
) -> i64 {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Movies,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "HD".to_owned(),
                media_type: MediaType::Movies,
                allowed: BTreeSet::from([
                    QualityTier::WebDl720p,
                    QualityTier::WebDl1080p,
                    QualityTier::BluRay1080p,
                ]),
                preferred_order: vec![
                    QualityTier::BluRay1080p,
                    QualityTier::WebDl1080p,
                    QualityTier::WebDl720p,
                ],
                upgrade_allowed: true,
                cutoff: QualityTier::BluRay1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let movie = storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(tmdb).expect("tmdb"),
            imdb_id: None,
            title: title.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: at(1),
        })
        .await
        .expect("movie");
    movie.id
}

// A Matroska file stating a 100-minute length, its bytes told apart by `tag`,
// so an upgrade judges it the same content as another such file.
fn mkv<P>(path: P, tag: &str)
where
    P: AsRef<Path>,
{
    let path = path.as_ref();
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut bytes =
        cider_test_support::media_files::mkv(Duration::from_mins(100)).expect("an mkv header");
    bytes.extend_from_slice(tag.as_bytes());
    std::fs::write(path, bytes).expect("write");
}

#[tokio::test]
async fn fresh_download_imports_file_and_records_rows() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;

    // The completed download: a save dir holding the matched release file.
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX");
    std::fs::create_dir_all(&release_dir).expect("mkdir");
    let media = release_dir.join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&media, b"the movie bytes").expect("write media");
    // A sample file that must NOT be imported.
    std::fs::write(release_dir.join("sample.mkv"), b"sample").expect("write sample");

    let client = FakeDownloadClient::completed("hash-1", "Fight Club", dl.path().to_path_buf());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-1", &MatchHint::default(), at(5_000))
        .await
        .expect("import");

    assert_eq!(
        1,
        outcomes.len(),
        "only the feature file imports, not the sample"
    );
    let ImportOutcome::Imported { file } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert_eq!(QualityTier::WebDl1080p, file.quality);
    let expected = format!("{root_path}/Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv");
    assert_eq!(expected, file.path);
    assert!(PathBuf::from(&file.path).exists(), "file landed on disk");

    // One MovieFile row and one Imported history row.
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len());
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert_eq!(1, history.len());
    assert_eq!(MovieHistoryKind::Imported, history[0].event);
    storage.close().await;
}

// Layout models a real qBittorrent + a co-located Sonarr sharing one download dir: a foreign Sonarr `.mkv` sits loose in the base, alongside cider's own torrent in its `MyMovie` subdir.
#[tokio::test]
async fn imports_only_content_path_not_sibling_files_in_shared_base() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // The library tracks ONLY MyMovie. The foreign release's title is not tracked,
    // so were it scanned it would surface as NoMovieMatch rather than silently
    // succeeding — but the real guarantee asserted below is that it is never read.
    let movie_id = seed_movie(&storage, &root_path, 12345, "MyMovie").await;

    // The shared base dir (qBittorrent's `save_path`) holds:
    //   <base>/foreign-show.s01e01.mkv        — a foreign torrent's file, loose in base
    //   <base>/MyMovie/MyMovie.1999.….mkv     — cider's own torrent, in its content dir
    // (seed_movie tracks MyMovie at year 1999, so the own file's year matches.)
    let base = TempDir::new().expect("shared base dir");
    let foreign = base.path().join("foreign-show.s01e01.mkv");
    std::fs::write(&foreign, b"foreign sonarr file - do not touch").expect("write foreign");
    let content_dir = base.path().join("MyMovie");
    std::fs::create_dir_all(&content_dir).expect("mkdir content");
    let own = content_dir.join("MyMovie.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&own, b"my movie bytes").expect("write own");

    let client = FakeDownloadClient::completed_with_base(
        "hash-1",
        "MyMovie",
        base.path().to_path_buf(),
        content_dir.clone(),
    );
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-1", &MatchHint::default(), at(5_000))
        .await
        .expect("import");

    // Exactly one file imported — cider's own — and the foreign file is untouched.
    assert_eq!(
        1,
        outcomes.len(),
        "only the torrent's own content_path file is imported, never a sibling",
    );
    let ImportOutcome::Imported { file } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert!(
        file.path.contains("MyMovie"),
        "the imported file is MyMovie, got {}",
        file.path,
    );

    // The foreign file stayed exactly where it was, byte-for-byte — never
    // hardlinked, relocated, or deleted.
    assert!(
        foreign.exists(),
        "the foreign Sonarr file must remain in place"
    );
    assert_eq!(
        b"foreign sonarr file - do not touch".to_vec(),
        std::fs::read(&foreign).expect("read foreign"),
        "the foreign file's bytes are untouched",
    );
    // No library directory was created for the foreign release title.
    assert!(
        !lib.path().join("Foreign Show (2001)").exists(),
        "no library entry for the foreign release",
    );

    // Exactly one MovieFile row (MyMovie), no foreign import recorded.
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "only MyMovie landed in the library");
    storage.close().await;
}

// A second tick over the same completed item (the loop polls every few seconds) is a no-op, and the destination is left byte-for-byte intact (a stream-and-overwrite would be observable as a content change).
#[tokio::test]
async fn recorded_hardlink_reimport_skips_via_inode_fast_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 604, "The Matrix").await;

    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("The.Matrix.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(
        &media,
        b"source bytes that the seeding torrent keeps serving",
    )
    .expect("write");
    let client = FakeDownloadClient::completed("m", "The Matrix", media.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let first = pipeline
        .on_download_complete(&client, "m", &MatchHint::default(), at(1))
        .await
        .expect("first import");
    let dest = match &first[0] {
        ImportOutcome::Imported { file } => file.path.clone(),
        other => panic!("expected Imported, got {other:?}"),
    };
    let dest_before = std::fs::read(&dest).expect("read landed dest");

    // Re-run the same completed download: destination is the hardlinked copy
    // (same inode as the still-seeding source), so the recorded row + inode
    // identity skip it without comparing bytes.
    let second = pipeline
        .on_download_complete(&client, "m", &MatchHint::default(), at(2))
        .await
        .expect("second import");
    assert!(
        matches!(second[0], ImportOutcome::SkippedIdentical { .. }),
        "a recorded hardlinked re-import is an idempotent skip; got {:?}",
        second[0],
    );
    assert_eq!(
        dest_before,
        std::fs::read(&dest).expect("read dest after skip"),
        "the skip never touches the destination",
    );
    assert_eq!(
        1,
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .len(),
        "the skip created no new row",
    );
    storage.close().await;
}

// A byte-identical file sits at its final library destination but NO `movie_files` row backs it (a DB failure landed the file but not the row on a prior tick, or the operator placed it out of band).
#[tokio::test]
async fn orphan_destination_with_no_db_row_is_adopted_then_skipped() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;

    // The movie starts un-imported: no file row backs it.
    assert!(
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .is_empty(),
        "movie starts with no file (un-imported)",
    );

    // The completed download's own file.
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    let bytes = b"the orphaned movie bytes";
    std::fs::write(&media, bytes).expect("write media");

    // A byte-identical file already sits at the FINAL destination with NO DB row
    // (the orphan): same bytes the source carries.
    let dest = format!("{root_path}/Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv");
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, bytes).expect("write orphan dest");

    let client = FakeDownloadClient::completed("hash-orphan", "Fight Club", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    // First tick: adopt the orphan — record the row, not a skip.
    let first = pipeline
        .on_download_complete(&client, "hash-orphan", &MatchHint::default(), at(5_000))
        .await
        .expect("first import");
    assert_eq!(1, first.len());
    let ImportOutcome::Imported { file } = &first[0] else {
        panic!("expected Imported (adopted), got {:?}", first[0]);
    };
    assert_eq!(
        dest, file.path,
        "the adopted file is the existing destination"
    );

    // The movie is no longer un-imported: exactly one file row at the destination,
    // with an Imported history row.
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the orphan is now recorded");
    assert_eq!(dest, files[0].path);
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.event == MovieHistoryKind::Imported),
        "an Imported history row was written for the adoption: {history:?}",
    );

    // Second tick (the loop re-processes the still-completed item): the row now
    // exists, so this is a true idempotent skip — the orphan is NOT re-processed.
    let second = pipeline
        .on_download_complete(&client, "hash-orphan", &MatchHint::default(), at(6_000))
        .await
        .expect("second import");
    assert_eq!(1, second.len());
    assert!(
        matches!(second[0], ImportOutcome::SkippedIdentical { .. }),
        "the recorded file is now an idempotent skip, got {:?}",
        second[0],
    );
    // Still exactly one file row — the second pass created nothing.
    assert_eq!(
        1,
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .len(),
        "the second tick re-processed nothing",
    );
    storage.close().await;
}

// This movie records nothing and the other movie keeps its row.
#[tokio::test]
async fn a_destination_recorded_for_another_movie_is_a_conflict_not_a_skip() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let other_id = seed_movie(&storage, &format!("{root_path}/other"), 551, "Zardoz").await;
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&media, b"the movie bytes").expect("write media");
    let dest = format!("{root_path}/Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv");
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::copy(&media, &dest).expect("copy the download's bytes into place");
    storage
        .movie_files()
        .insert(&movie_file(
            other_id,
            dest.clone(),
            15,
            QualityTier::WebDl1080p,
            at(100),
        ))
        .await
        .expect("record the destination on the other movie");
    let client = FakeDownloadClient::completed("hash-other-movie", "Fight Club", media.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-other-movie",
            &MatchHint::default(),
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        (
            vec![ImportOutcome::Conflict {
                source: media.display().to_string(),
                destination: dest.clone(),
            }],
            Vec::<String>::new(),
            vec![dest],
        ),
        (
            outcomes,
            recorded_paths(&storage, movie_id).await,
            recorded_paths(&storage, other_id).await,
        ),
        "the import never takes another movie's file for its own",
    );
    storage.close().await;
}

async fn recorded_paths(storage: &Storage, movie_id: i64) -> Vec<String> {
    storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("movie files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

// One `Failed` history row for the movie and one import-conflict event.
#[tokio::test]
async fn a_repolled_conflict_is_recorded_and_published_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 13, "Conflict Movie").await;
    let dest_dir = lib.path().join("Conflict Movie (1999)");
    std::fs::create_dir_all(&dest_dir).expect("mkdir dest");
    std::fs::write(
        dest_dir.join("Conflict Movie (1999) WEBDL-1080p.mkv"),
        b"PRE-EXISTING DIFFERENT CONTENT",
    )
    .expect("write existing");
    let dl = TempDir::new().expect("download dir");
    let media = dl
        .path()
        .join("Conflict.Movie.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, b"incoming content").expect("write incoming");
    let client = FakeDownloadClient::completed("repolled", "Conflict Movie", media);
    let capture = conflicts::capture().await;
    let pipeline = ImportPipeline::new(&storage, &capture.bus, &[], AdoptionLock::default());

    for poll in [9, 10] {
        pipeline
            .on_download_complete(&client, "repolled", &MatchHint::default(), at(poll))
            .await
            .expect("import runs");
    }
    capture
        .bus
        .publish(Event::MediaImportConflict(MediaImportConflict {
            movie_id,
            tmdb_id: TmdbId::try_from(13_u32).expect("tmdb"),
            title: "Conflict Movie".to_owned(),
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert_eq!(
        (
            1,
            vec![
                dest_dir
                    .join("Conflict Movie (1999) WEBDL-1080p.mkv")
                    .display()
                    .to_string(),
                conflicts::SENTINEL.to_owned(),
            ],
        ),
        (
            storage
                .movie_history()
                .by_movie(movie_id)
                .await
                .expect("history")
                .iter()
                .filter(|row| row.event == MovieHistoryKind::Failed)
                .count(),
            conflicts::destinations(&capture.server).await,
        ),
        "two polls of one conflict record one Failed row and publish one event",
    );
    storage.close().await;
}

// The stored detail folds the root's double space, so the once check compares the stored text.
#[tokio::test]
async fn a_repolled_conflict_at_a_spaced_destination_is_recorded_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().join("movies  library");
    let root_path = root.to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 13, "Conflict Movie").await;
    let dest_dir = root.join("Conflict Movie (1999)");
    std::fs::create_dir_all(&dest_dir).expect("mkdir dest");
    let destination = dest_dir.join("Conflict Movie (1999) WEBDL-1080p.mkv");
    std::fs::write(&destination, b"PRE-EXISTING DIFFERENT CONTENT").expect("write existing");
    let dl = TempDir::new().expect("download dir");
    let media = dl
        .path()
        .join("Conflict.Movie.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, b"incoming content").expect("write incoming");
    let client = FakeDownloadClient::completed("repolled", "Conflict Movie", media);
    let capture = conflicts::capture().await;
    let pipeline = ImportPipeline::new(&storage, &capture.bus, &[], AdoptionLock::default());

    for poll in [9, 10] {
        pipeline
            .on_download_complete(&client, "repolled", &MatchHint::default(), at(poll))
            .await
            .expect("import runs");
    }
    capture
        .bus
        .publish(Event::MediaImportConflict(MediaImportConflict {
            movie_id,
            tmdb_id: TmdbId::try_from(13_u32).expect("tmdb"),
            title: "Conflict Movie".to_owned(),
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert_eq!(
        (
            1,
            vec![
                destination.display().to_string(),
                conflicts::SENTINEL.to_owned()
            ],
        ),
        (
            storage
                .movie_history()
                .by_movie(movie_id)
                .await
                .expect("history")
                .iter()
                .filter(|row| row.event == MovieHistoryKind::Failed)
                .count(),
            conflicts::destinations(&capture.server).await,
        ),
        "two polls of a conflict whose stored detail is folded record one Failed row and \
         publish one event",
    );
    storage.close().await;
}

#[tokio::test]
async fn conflict_emits_event_and_records_failed_history() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 13, "Conflict Movie").await;

    // Pre-place a DIFFERENT file at the destination the import will target.
    let dest_dir = lib.path().join("Conflict Movie (1999)");
    std::fs::create_dir_all(&dest_dir).expect("mkdir dest");
    std::fs::write(
        dest_dir.join("Conflict Movie (1999) WEBDL-1080p.mkv"),
        b"PRE-EXISTING DIFFERENT CONTENT",
    )
    .expect("write existing");

    let dl = TempDir::new().expect("download dir");
    let media = dl
        .path()
        .join("Conflict.Movie.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, b"incoming content").expect("write incoming");
    let client = FakeDownloadClient::completed("c", "Conflict Movie", media.clone());

    // A bus with a subscriber so we can assert the conflict event was delivered.
    // Own listener, not `MockServer::start`'s process-global pool: a pooled
    // server is recycled to the next test the moment this one drops it, so a
    // delivery still in flight when a test ends lands on whichever capture now
    // holds that port and breaks its `expect(1)`.
    let server = wiremock::MockServer::builder().start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let url = url::Url::parse(&format!("{}/hook", server.uri())).expect("subscriber url");
    let sub = Subscriber::new(
        "conflicts",
        SafeWebhookUrl::from_url_trusted(url),
        None,
        vec!["cider.media.import_conflict.v1".to_owned()],
    );
    let (bus, _disp) = EventBus::start(BusConfig::default(), vec![sub]).expect("event bus");

    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .on_download_complete(&client, "c", &MatchHint::default(), at(9))
        .await
        .expect("import runs");
    assert!(
        matches!(outcomes[0], ImportOutcome::Conflict { .. }),
        "got {:?}",
        outcomes[0],
    );

    // The source is left intact (never overwritten / moved), and the existing
    // destination is untouched.
    assert!(media.exists(), "source preserved on conflict");
    assert_eq!(
        b"PRE-EXISTING DIFFERENT CONTENT".to_vec(),
        std::fs::read(dest_dir.join("Conflict Movie (1999) WEBDL-1080p.mkv")).expect("read"),
    );
    // A Failed history row records the conflict; no MovieFile row was written.
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert_eq!(1, history.len());
    assert_eq!(MovieHistoryKind::Failed, history[0].event);
    assert!(
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("f")
            .is_empty()
    );

    let outcome = await_delivery(&bus, "conflicts").await;
    assert_eq!(DeliveryOutcome::Delivered, outcome);
    storage.close().await;
}

#[tokio::test]
async fn upgrade_replaces_existing_file_in_one_txn() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 77, "Upgrade Me").await;

    // Existing lower-quality file, of the same length as the release.
    let old_path = format!("{root_path}/Upgrade Me (1999)/old-720p.mkv");
    mkv(&old_path, "old 720p");
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            old_path,
            10,
            QualityTier::WebDl720p,
            at(1),
        ))
        .await
        .expect("seed existing file");

    // A 1080p release — a strict upgrade over the existing 720p.
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Upgrade.Me.1999.1080p.WEB-DL.x264-NEW.mkv");
    mkv(&media, "better quality");
    let client = FakeDownloadClient::completed("u", "Upgrade Me", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "u", &MatchHint::default(), at(100))
        .await
        .expect("upgrade import");
    let ImportOutcome::Upgraded {
        file,
        previous_quality,
    } = &outcomes[0]
    else {
        panic!("expected Upgraded, got {:?}", outcomes[0]);
    };
    assert_eq!(QualityTier::WebDl1080p, file.quality);
    assert_eq!(QualityTier::WebDl720p, *previous_quality);

    // The replaced row is gone and the new row is present — exactly one file row.
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "upgrade replaces, not appends");
    assert_eq!(QualityTier::WebDl1080p, files[0].quality);
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert_eq!(MovieHistoryKind::Upgraded, history[0].event);
    storage.close().await;
}

// The superseded file must be removed from disk, not just from the `movie_files` table — otherwise the old copy lingers and doubles library disk usage.
#[tokio::test]
async fn upgrade_deletes_the_superseded_file_from_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 77, "Upgrade Me").await;

    // Pre-seed an existing lower-quality file BOTH on disk and as a row, at a
    // path distinct from where the 1080p upgrade lands.
    let old_path = format!("{root_path}/Upgrade Me (1999)/Upgrade Me (1999) WEBDL-720p.mkv");
    mkv(&old_path, "old 720p");
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            old_path.clone(),
            14,
            QualityTier::WebDl720p,
            at(1),
        ))
        .await
        .expect("seed existing file");

    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Upgrade.Me.1999.1080p.WEB-DL.x264-NEW.mkv");
    mkv(&media, "better quality");
    let client = FakeDownloadClient::completed("u", "Upgrade Me", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "u", &MatchHint::default(), at(100))
        .await
        .expect("upgrade import");
    let ImportOutcome::Upgraded { file, .. } = &outcomes[0] else {
        panic!("expected Upgraded, got {:?}", outcomes[0]);
    };

    assert!(
        !PathBuf::from(&old_path).exists(),
        "the replaced file is deleted from disk after the upgrade",
    );
    assert!(
        PathBuf::from(&file.path).exists(),
        "the new file is on disk",
    );
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "only the new file row remains");
    assert_eq!(file.path, files[0].path);
    storage.close().await;
}

#[tokio::test]
async fn non_upgrade_is_rejected_without_writing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 88, "Same Quality").await;

    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            format!("{root_path}/Same Quality (1999)/existing-1080p.mkv"),
            10,
            QualityTier::WebDl1080p,
            at(1),
        ))
        .await
        .expect("seed");

    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Same.Quality.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, b"same tier").expect("write");
    let client = FakeDownloadClient::completed("s", "Same Quality", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let err = pipeline
        .on_download_complete(&client, "s", &MatchHint::default(), at(1))
        .await
        .expect_err("a same-tier release is not an upgrade");
    assert!(
        matches!(err, ImportError::NotAnUpgrade { .. }),
        "got {err:?}",
    );
    // No new file row, no history row.
    assert_eq!(
        1,
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("f")
            .len()
    );
    storage.close().await;
}

#[tokio::test]
async fn a_file_naming_no_tier_takes_its_download_folders_tier() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 949, "Heat").await;
    let held = format!("{root_path}/Heat (1999)/Heat (1999) WEBDL-720p.mkv");
    mkv(&held, "held 720p");
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            held,
            10,
            QualityTier::WebDl720p,
            at(1),
        ))
        .await
        .expect("seed held file");
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Heat.1999.1080p.BluRay.x264-GRP");
    mkv(release_dir.join("movie.mkv"), "the bluray");
    let size_bytes = std::fs::metadata(release_dir.join("movie.mkv"))
        .expect("source size")
        .len();
    let client = FakeDownloadClient::completed("heat", "Heat", release_dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "heat",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: None,
            },
            at(100),
        )
        .await
        .expect("the folder's tier is an upgrade over the held 720p");

    let ImportOutcome::Upgraded { file, .. } = &outcomes[0] else {
        panic!("expected Upgraded, got {:?}", outcomes[0]);
    };
    assert_eq!(
        vec![ImportOutcome::Upgraded {
            file: MovieFile {
                id: file.id,
                movie_id,
                path: format!("{root_path}/Heat (1999)/Heat (1999) Bluray-1080p.mkv"),
                size_bytes,
                quality: QualityTier::BluRay1080p,
                added_at: at(100),
                grab_id: None,
            },
            previous_quality: QualityTier::WebDl720p,
        }],
        outcomes,
    );
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        vec![QualityTier::BluRay1080p],
        files.iter().map(|row| row.quality).collect::<Vec<_>>(),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_claimed_file_naming_no_tier_takes_its_grabs_release_title_tier() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 949, "Heat").await;
    let held = format!("{root_path}/Heat (1999)/Heat (1999) WEBDL-720p.mkv");
    mkv(&held, "held 720p");
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            held,
            10,
            QualityTier::WebDl720p,
            at(1),
        ))
        .await
        .expect("seed held file");
    let grab_id = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: "rid-heat".to_owned(),
            title: "Heat.1999.1080p.BluRay.x264-GRP".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some("heat".to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("grab")
        .id;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("a1b2c3d4");
    mkv(release_dir.join("a1b2c3d4.mkv"), "the bluray");
    let client = FakeDownloadClient::completed("heat", "a1b2c3d4", release_dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    pipeline
        .on_download_complete(
            &client,
            "heat",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: Some(grab_id),
            },
            at(100),
        )
        .await
        .expect("the grab's release title is an upgrade over the held 720p");

    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        vec![QualityTier::BluRay1080p],
        files.iter().map(|row| row.quality).collect::<Vec<_>>(),
        "a file whose name and folder name no tier lands at the tier its grab's release title names",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_folder_tiered_file_too_small_for_the_runtime_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie_running(&storage, &root_path, 949, "Heat", Some(100)).await;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Heat.1999.1080p.BluRay.x264-GRP");
    let source = release_dir.join("movie.mkv");
    mkv(&source, "a tiny fake");

    let (result, files) = import_too_small(&storage, movie_id, release_dir).await;

    assert_refused_for_the_runtime(&source, 4_000_000, result);
    assert!(files.is_empty(), "nothing is recorded: {files:?}");
}

#[tokio::test]
async fn a_tiny_file_naming_1080p_cam_is_refused_for_the_runtime() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie_running(&storage, &root_path, 949, "Heat", Some(100)).await;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Heat.1999.1080p.CAM.x264-GRP");
    let source = release_dir.join("Heat.1999.1080p.CAM.x264-GRP.mkv");
    mkv(&source, "a tiny fake");

    let (result, files) = import_too_small(&storage, movie_id, release_dir).await;

    assert_refused_for_the_runtime(&source, 4_000_000, result);
    assert!(files.is_empty(), "nothing is recorded: {files:?}");
}

#[tokio::test]
async fn a_tiny_file_tagged_bluray_1080p_beside_a_480p_token_is_refused_for_the_runtime() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie_running(&storage, &root_path, 949, "Heat", Some(100)).await;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Heat.1999.1080p.BluRay.x264-GRP");
    let source = release_dir.join("Heat.1999.480p Bluray-1080p.mkv");
    mkv(&source, "a tiny fake");

    let (result, files) = import_too_small(&storage, movie_id, release_dir).await;

    assert_refused_for_the_runtime(&source, 4_000_000, result);
    assert!(files.is_empty(), "nothing is recorded: {files:?}");
}

async fn import_too_small(
    storage: &Storage,
    movie_id: i64,
    release_dir: PathBuf,
) -> (Result<Vec<ImportOutcome>, ImportError>, Vec<MovieFile>) {
    let client = FakeDownloadClient::completed("heat", "Heat", release_dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(storage, &bus, &[], AdoptionLock::default());
    let result = pipeline
        .on_download_complete(
            &client,
            "heat",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: None,
            },
            at(100),
        )
        .await;
    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    storage.close().await;
    (result, files)
}

fn assert_refused_for_the_runtime(
    source: &Path,
    minimum_bytes_per_minute: u64,
    result: Result<Vec<ImportOutcome>, ImportError>,
) {
    let size_bytes = std::fs::metadata(source).expect("source size").len();
    let Err(ImportError::ImplausibleForRuntime {
        path,
        release,
        runtime_minutes,
        actual_bytes_per_minute,
        minimum_bytes_per_minute: minimum,
    }) = result
    else {
        panic!("a few hundred bytes for a 100-minute movie: {result:?}");
    };
    assert_eq!(
        (
            source.display().to_string(),
            "Heat".to_owned(),
            100,
            size_bytes / 100,
            minimum_bytes_per_minute,
        ),
        (
            path,
            release,
            runtime_minutes,
            actual_bytes_per_minute,
            minimum
        ),
    );
}

#[tokio::test]
async fn unknown_download_id_is_not_found() {
    let TestStorage { storage, dir: _db } = storage().await;
    let dl = TempDir::new().expect("dl");
    let client = FakeDownloadClient::completed("present", "x", dl.path().to_path_buf());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let err = pipeline
        .on_download_complete(&client, "absent", &MatchHint::default(), at(1))
        .await
        .expect_err("absent id");
    assert!(
        matches!(err, ImportError::DownloadItemNotFound { .. }),
        "got {err:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn no_matching_movie_is_reported() {
    let TestStorage { storage, dir: _db } = storage().await;
    // No movie seeded.
    let dl = TempDir::new().expect("dl");
    let media = dl.path().join("Some.Unknown.Film.2020.1080p.WEB-DL-X.mkv");
    std::fs::write(&media, b"x").expect("write");
    let client = FakeDownloadClient::completed("n", "Unknown", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let err = pipeline
        .on_download_complete(&client, "n", &MatchHint::default(), at(1))
        .await
        .expect_err("no movie matches");
    assert!(
        matches!(err, ImportError::NoMovieMatch { .. }),
        "got {err:?}",
    );
    storage.close().await;
}

// A malicious torrent that ships a SYMLINK with a media extension (e.g. `Movie.mkv -> /etc/passwd`) must not be importable.
#[tokio::test]
async fn symlinked_media_is_not_imported() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_movie(&storage, &root_path, 999, "Symlink Trap").await;

    // The "sensitive" target the symlink points at, outside the download.
    let secret_dir = TempDir::new().expect("secret dir");
    let secret = secret_dir.path().join("secret.txt");
    std::fs::write(&secret, b"root:x:0:0:secret system file").expect("write secret");

    // The completed download: a save dir whose only media-extension entry is a
    // symlink to the secret file.
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Symlink.Trap.1999.1080p.WEB-DL-X");
    std::fs::create_dir_all(&release_dir).expect("mkdir");
    let link = release_dir.join("Symlink.Trap.1999.1080p.WEB-DL-X.mkv");
    std::os::unix::fs::symlink(&secret, &link).expect("symlink");

    let client = FakeDownloadClient::completed("trap", "Symlink Trap", dl.path().to_path_buf());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let err = pipeline
        .on_download_complete(&client, "trap", &MatchHint::default(), at(1))
        .await
        .expect_err("a symlink is not importable media");
    assert!(
        matches!(err, ImportError::NoMediaFile { .. }),
        "got {err:?}",
    );

    // Nothing was copied into the library: no destination dir, no file rows.
    assert!(
        !lib.path().join("Symlink Trap (1999)").exists(),
        "no library directory was created for the symlinked release",
    );
    // The secret content never reached the library tree.
    let leaked = std::fs::read_dir(lib.path())
        .expect("read lib")
        .flatten()
        .next()
        .is_some();
    assert!(!leaked, "the library root stayed empty");
    storage.close().await;
}

// Guards the `save_path.is_file()` fast path, which follows symlinks via `is_file()` and would otherwise import the link target.
#[tokio::test]
async fn symlink_save_path_is_not_imported() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_movie(&storage, &root_path, 998, "Direct Link").await;

    let secret_dir = TempDir::new().expect("secret dir");
    let secret = secret_dir.path().join("secret.bin");
    std::fs::write(&secret, b"do not exfiltrate").expect("write secret");

    let dl = TempDir::new().expect("download dir");
    let link = dl.path().join("Direct.Link.1999.1080p.WEB-DL-X.mkv");
    std::os::unix::fs::symlink(&secret, &link).expect("symlink");

    let client = FakeDownloadClient::completed("link", "Direct Link", link);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let err = pipeline
        .on_download_complete(&client, "link", &MatchHint::default(), at(1))
        .await
        .expect_err("a symlink save path is not importable media");
    assert!(
        matches!(err, ImportError::NoMediaFile { .. }),
        "got {err:?}",
    );
    storage.close().await;
}

// Two files that are identical except for their final bytes must resolve as a CONFLICT, not an idempotent skip.
#[tokio::test]
async fn large_files_differing_at_end_resolve_as_conflict() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 555, "Big Movie").await;

    // Pre-place the destination with content that matches the incoming file for
    // all but the last byte, spanning several 64 KiB compare chunks.
    let size = 64 * 1024 * 5 + 17;
    let mut existing_bytes = vec![0xABu8; size];
    let mut incoming_bytes = existing_bytes.clone();
    *existing_bytes.last_mut().expect("non-empty") = 0x00;
    *incoming_bytes.last_mut().expect("non-empty") = 0xFF;

    let dest_dir = lib.path().join("Big Movie (1999)");
    std::fs::create_dir_all(&dest_dir).expect("mkdir dest");
    std::fs::write(
        dest_dir.join("Big Movie (1999) WEBDL-1080p.mkv"),
        &existing_bytes,
    )
    .expect("write existing");

    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Big.Movie.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, &incoming_bytes).expect("write incoming");
    let client = FakeDownloadClient::completed("big", "Big Movie", media.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "big", &MatchHint::default(), at(1))
        .await
        .expect("import runs");
    assert!(
        matches!(outcomes[0], ImportOutcome::Conflict { .. }),
        "files differing at the end must be a conflict, got {:?}",
        outcomes[0],
    );

    // The existing destination is untouched and the source is preserved.
    assert_eq!(
        existing_bytes,
        std::fs::read(dest_dir.join("Big Movie (1999) WEBDL-1080p.mkv")).expect("read dest"),
    );
    assert!(media.exists(), "source preserved on conflict");
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert_eq!(MovieHistoryKind::Failed, history[0].event);
    storage.close().await;
}

// Two byte-identical large multi-chunk files resolve as an idempotent skip, proving the streaming compare returns `true` across chunk boundaries rather than only on a trivially-small file.
#[tokio::test]
async fn large_identical_files_resolve_as_skip() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 556, "Same Big").await;

    let size = 64 * 1024 * 3 + 5;
    let bytes = vec![0x5Au8; size];

    let dest_dir = lib.path().join("Same Big (1999)");
    std::fs::create_dir_all(&dest_dir).expect("mkdir dest");
    let dest = dest_dir.join("Same Big (1999) WEBDL-1080p.mkv");
    std::fs::write(&dest, &bytes).expect("write dest");
    // The destination is already RECORDED (a prior import's row), so a re-run of
    // the same large download is a genuine idempotent skip — not the
    // orphan-adoption path, which fires only when no row backs the destination.
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            dest.to_string_lossy().into_owned(),
            u64::try_from(size).expect("size fits u64"),
            QualityTier::WebDl1080p,
            at(1),
        ))
        .await
        .expect("seed existing file row");

    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Same.Big.1999.1080p.WEB-DL.x264-X.mkv");
    std::fs::write(&media, &bytes).expect("write incoming");
    let client = FakeDownloadClient::completed("sb", "Same Big", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "sb", &MatchHint::default(), at(1))
        .await
        .expect("import runs");
    assert!(
        matches!(outcomes[0], ImportOutcome::SkippedIdentical { .. }),
        "byte-identical large files are an idempotent skip, got {:?}",
        outcomes[0],
    );
    // Still exactly the one pre-recorded row — the skip created nothing.
    assert_eq!(
        1,
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("f")
            .len(),
        "a skip writes no new file row",
    );
    storage.close().await;
}

// Used by the title-contained match test, which needs a non-1999 year.
async fn seed_movie_with_year(
    storage: &Storage,
    root_path: &str,
    tmdb: u32,
    title: &str,
    year: u16,
) -> i64 {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Movies,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "HD".to_owned(),
                media_type: MediaType::Movies,
                allowed: BTreeSet::from([QualityTier::BluRay1080p]),
                preferred_order: vec![QualityTier::BluRay1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::BluRay1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let movie = storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(tmdb).expect("tmdb"),
            imdb_id: None,
            title: title.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(year),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: at(1),
        })
        .await
        .expect("movie");
    movie.id
}

// The auto-import loop runs with NO match hint, so it falls to a title-parse match.
#[tokio::test]
async fn release_title_superset_of_library_title_imports_by_year_then_contained() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie_with_year(&storage, &root_path, 653, "Nosferatu", 1922).await;

    let dl = TempDir::new().expect("download dir");
    let media = dl
        .path()
        .join("Nosferatu A Symphony of Horror 1922 Tinted 1080p BluRay HEVC x265 5.1 BONE.mkv");
    std::fs::write(&media, b"the tinted print").expect("write media");

    let client = FakeDownloadClient::completed("hash-nosferatu", "Nosferatu", media.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    // No hint — exactly the auto-import loop's call shape.
    let outcomes = pipeline
        .on_download_complete(&client, "hash-nosferatu", &MatchHint::default(), at(5_000))
        .await
        .expect("import lands");

    assert_eq!(1, outcomes.len(), "the single feature file imports");
    let ImportOutcome::Imported { file } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert_eq!(
        movie_id, file.movie_id,
        "matched the 1922 library Nosferatu"
    );
    let expected = format!("{root_path}/Nosferatu (1922)/Nosferatu (1922) Bluray-1080p.mkv");
    assert_eq!(expected, file.path);
    assert!(
        std::path::Path::new(&file.path).exists(),
        "the file physically landed in the library",
    );
    storage.close().await;
}

// Bounded by a real timeout so a hang fails the test rather than wedging the suite.
async fn await_delivery(bus: &EventBus, name: &str) -> DeliveryOutcome {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let health = bus.subscriber_health(name).expect("health handle");
            if let Some(record) = health.snapshot().recent.last().copied() {
                return record.outcome;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("delivery recorded within timeout")
}

async fn load_movie(storage: &Storage, id: i64) -> cider_core::Movie {
    storage
        .movies()
        .by_id(id)
        .await
        .expect("load movie")
        .expect("movie present")
        .movie
}

async fn movie_grab(storage: &Storage, movie_id: i64, handle: &str) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{handle}"),
            title: format!("release {handle}"),
            indexer: None,
            download_client: 1,
            external_id: Some(handle.to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("grab")
        .id
}

// `(grab_id, added_at)` of every `movie_files` row, by id, read from the table itself rather than from the row the pipeline returned.
async fn movie_file_grab_links(storage: &Storage) -> Vec<(Option<i64>, i64)> {
    sqlx::query_as("SELECT grab_id, added_at FROM movie_files ORDER BY id")
        .fetch_all(storage.pool().read())
        .await
        .expect("movie file grab links")
}

#[tokio::test]
async fn an_import_with_no_grab_in_its_hint_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&media, b"the movie bytes").expect("write media");
    let client = FakeDownloadClient::completed("hash-1", "Fight Club", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(&client, "hash-1", &MatchHint::default(), at(5_000))
        .await
        .expect("import");

    assert_eq!(
        vec![(None, 5_000)],
        movie_file_grab_links(&storage).await,
        "an import no grab produced stores its file row unlinked, stamped at the import",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_import_hinted_with_no_grab_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let dl = TempDir::new().expect("download dir");
    let source = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&source, b"the movie bytes").expect("write media");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .import_file(
            &source,
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: None,
            },
            &[],
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![(None, 5_000)],
        movie_file_grab_links(&storage).await,
        "a file imported with no grab in its hint came from no grab, so its row stays unlinked",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grabbed_download_links_its_file_to_the_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let grab_id = movie_grab(&storage, movie_id, "hash-1").await;
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&media, b"the movie bytes").expect("write media");
    let client = FakeDownloadClient::completed("hash-1", "Fight Club", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-1",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: Some(grab_id),
            },
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![(Some(grab_id), 5_000)],
        movie_file_grab_links(&storage).await,
        "the imported file's row records the grab it landed from, stamped at the import",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_upgrade_links_the_replacing_file_to_the_upgrade_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 77, "Upgrade Me").await;
    let first = movie_grab(&storage, movie_id, "hash-720p").await;
    let upgrade = movie_grab(&storage, movie_id, "hash-1080p").await;
    let old_path = format!("{root_path}/Upgrade Me (1999)/old-720p.mkv");
    mkv(&old_path, "old 720p");
    storage
        .movie_files()
        .insert(&NewMovieFile {
            grab_id: Some(first),
            ..movie_file(movie_id, old_path, 10, QualityTier::WebDl720p, at(1))
        })
        .await
        .expect("seed the 720p file its grab landed");
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Upgrade.Me.1999.1080p.WEB-DL.x264-NEW.mkv");
    mkv(&media, "better quality");
    let client = FakeDownloadClient::completed("hash-1080p", "Upgrade Me", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    pipeline
        .on_download_complete(
            &client,
            "hash-1080p",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: Some(upgrade),
            },
            at(100),
        )
        .await
        .expect("upgrade import");

    assert_eq!(
        vec![(Some(upgrade), 100)],
        movie_file_grab_links(&storage).await,
        "the upgrade leaves one row, linked to the grab that landed the 1080p file",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_orphan_adopted_by_a_grabbed_download_links_to_that_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let grab_id = movie_grab(&storage, movie_id, "hash-orphan").await;
    let bytes = b"the orphaned movie bytes";
    let dl = TempDir::new().expect("download dir");
    let media = dl.path().join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv");
    std::fs::write(&media, bytes).expect("write media");
    let dest = format!("{root_path}/Fight Club (1999)/Fight Club (1999) WEBDL-1080p.mkv");
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, bytes).expect("write orphan dest");
    let client = FakeDownloadClient::completed("hash-orphan", "Fight Club", media);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-orphan",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: Some(grab_id),
            },
            at(5_000),
        )
        .await
        .expect("adopting import");

    assert_eq!(
        (true, vec![(Some(grab_id), 5_000)]),
        (
            matches!(&outcomes[..], [ImportOutcome::Imported { file }] if file.path == dest),
            movie_file_grab_links(&storage).await,
        ),
        "the orphan is adopted as an import whose row records the grab that carried \
         its bytes",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;
    let on_disk = lib.path().join("My Films").join("fight club [1999].mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"movie bytes already on disk").expect("write");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        vec![(None, 5_000)],
        movie_file_grab_links(&storage).await,
        "a scan-adopted file came from no grab, so its row stays unlinked",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_movie_file_at_its_own_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    // An arbitrary layout cider never would have created.
    let on_disk = lib.path().join("My Films").join("fight club [1999].mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"movie bytes already on disk").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        vec![on_disk.display().to_string()],
        files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "one movie_files row, recorded at the file's own path, unmoved",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_writes_imported_history_row() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|r| r.event == MovieHistoryKind::Imported),
        "an Imported history row was written for the adoption: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_does_not_mutate_the_filesystem() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"movie bytes already on disk").expect("write");

    let before = scan_fixture::fingerprint_tree(&[lib.path()]);

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        before,
        scan_fixture::fingerprint_tree(&[lib.path()]),
        "adoption moved / renamed / copied / hardlinked / touched nothing",
    );
    storage.close().await;
}

// A second adoption of the same path inserts no second row (leaf-path `by_path` dedup), so a re-scan never double-imports.
#[tokio::test]
async fn adopt_in_place_is_idempotent_on_the_leaf_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("first adopt");
    pipeline
        .adopt_in_place(&movie, &on_disk, at(6_000))
        .await
        .expect("second adopt");

    assert_eq!(
        1,
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .len(),
        "the second adoption of the same path created no second row",
    );
    storage.close().await;
}

// The adopting movie records nothing and the other movie keeps its row.
#[tokio::test]
async fn adopt_in_place_reports_a_file_recorded_for_another_movie_as_a_conflict() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let holder_id = seed_movie(&storage, &format!("{root_path}/holder"), 550, "Fight Club").await;
    let adopter_id = seed_movie(&storage, &format!("{root_path}/adopter"), 551, "Zardoz").await;
    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&load_movie(&storage, holder_id).await, &on_disk, at(5_000))
        .await
        .expect("the holder adopts the file");

    let outcome = pipeline
        .adopt_in_place(&load_movie(&storage, adopter_id).await, &on_disk, at(6_000))
        .await
        .expect("the second adopt");

    let path = on_disk.display().to_string();
    assert_eq!(
        (
            ImportOutcome::Conflict {
                source: path.clone(),
                destination: path.clone(),
            },
            Vec::<String>::new(),
            vec![path],
        ),
        (
            outcome,
            recorded_paths(&storage, adopter_id).await,
            recorded_paths(&storage, holder_id).await,
        ),
        "the adopt never takes another movie's file for its own",
    );
    storage.close().await;
}

// The `movie_files.quality` column is `NOT NULL`, so the scan writes a tier, never a null.
#[tokio::test]
async fn adopted_movie_file_defaults_to_unknown_quality() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        QualityTier::Unknown,
        files[0].quality,
        "adopted quality is the Unknown tier, never a null",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_the_tier_its_name_states() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib
        .path()
        .join("Fight Club (1999)")
        .join("Fight Club (1999) 1080p.BluRay.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        vec![QualityTier::BluRay1080p],
        files.iter().map(|file| file.quality).collect::<Vec<_>>(),
        "an adopted file records the tier its name states, as an imported one does",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_extra_records_the_unknown_tier_whatever_its_name_states() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib
        .path()
        .join("Fight Club (1999)")
        .join("Extras")
        .join("Making of 1080p.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files");
    assert_eq!(
        vec![QualityTier::Unknown],
        files.iter().map(|file| file.quality).collect::<Vec<_>>(),
        "a Plex extra never stands for the movie's quality",
    );
    storage.close().await;
}

// Once the operator unmonitors it, re-adopting the recorded path leaves it unmonitored.
#[tokio::test]
async fn adopt_in_place_monitors_the_movie_it_records() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    // The pre-adopt state the scan creates: added unmonitored, no file.
    storage
        .movies()
        .update(
            movie_id,
            &MovieUpdate {
                monitored: Some(false),
                ..MovieUpdate::default()
            },
        )
        .await
        .expect("unmonitor");
    let movie = load_movie(&storage, movie_id).await;

    let on_disk = lib.path().join("Fight Club (1999)").join("Fight Club.mkv");
    std::fs::create_dir_all(on_disk.parent().expect("parent")).expect("mkdir");
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect("adopt in place");
    let adopted = load_movie(&storage, movie_id).await.monitored;
    storage
        .movies()
        .set_monitored(movie_id, false)
        .await
        .expect("the operator unmonitors the movie");
    pipeline
        .adopt_in_place(&movie, &on_disk, at(6_000))
        .await
        .expect("re-adopt");
    let readopted = load_movie(&storage, movie_id).await.monitored;

    assert_eq!(
        (true, false),
        (adopted, readopted),
        "the adopt monitored the movie with its file; re-adopting the recorded path left the \
         operator's flag alone",
    );
    storage.close().await;
}

// The `movie_files.path` TEXT column cannot round-trip it.
#[tokio::test]
async fn adopt_in_place_rejects_a_non_utf8_path() {
    use std::os::unix::ffi::OsStrExt as _;
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(&storage, &root_path, 550, "Fight Club").await;
    let movie = load_movie(&storage, movie_id).await;

    // 0xFF is never valid UTF-8, so the path has no lossless `str` form.
    let on_disk = lib
        .path()
        .join(std::ffi::OsStr::from_bytes(b"fight club \xff.mkv"));
    std::fs::write(&on_disk, b"bytes").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let err = pipeline
        .adopt_in_place(&movie, &on_disk, at(5_000))
        .await
        .expect_err("a non-UTF-8 path is rejected, not adopted");
    assert!(
        matches!(err, ImportError::File(_)),
        "rejected as a file error: {err:?}",
    );
    assert!(
        storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
            .is_empty(),
        "no movie_files row was written for the rejected path",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failing_plex_refresh_still_imports_the_movie() {
    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _db } = storage().await;
    let staged = staged_fight_club(&storage, "hash-plex-500").await;
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Movies)];
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &staged.client,
            "hash-plex-500",
            &MatchHint::default(),
            at(5_000),
        )
        .await
        .expect("the import completes despite a failing plex refresh");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { .. }]),
        "the movie still imports: {outcomes:?}",
    );
    let files = storage
        .movie_files()
        .by_movie(staged.movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the imported file row is present");
    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    assert_eq!(1, received.len(), "the refresh reached plex and failed");
    storage.close().await;
}

// The movie twin of tv_pipeline.rs's `a_hung_plex_refresh_does_not_stall_the_import`:
// real clock by necessity, the stall lives in the wiremock response, and
// the margin is wide (a 2s stall vs a 50ms bound, asserted under 1s).
#[cfg(feature = "test-util")]
#[tokio::test]
async fn a_hung_plex_refresh_does_not_stall_the_movie_import() {
    use std::time::Instant;

    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    const PLEX_STALL: Duration = Duration::from_secs(2);
    const REFRESH_TIMEOUT: Duration = Duration::from_millis(50);

    let TestStorage { storage, dir: _db } = storage().await;
    let staged = staged_fight_club(&storage, "hash-plex-hung").await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(PLEX_STALL))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Movies)];
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default())
        .with_refresh_timeout(REFRESH_TIMEOUT);

    let started = Instant::now();
    let outcomes = pipeline
        .on_download_complete(
            &staged.client,
            "hash-plex-hung",
            &MatchHint::default(),
            at(5_000),
        )
        .await
        .expect("the import completes despite a hung plex refresh");
    let elapsed = started.elapsed();

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { .. }]),
        "the movie still imports: {outcomes:?}",
    );
    let files = storage
        .movie_files()
        .by_movie(staged.movie_id)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the imported file landed");
    assert!(
        elapsed < Duration::from_secs(1),
        "the refresh timeout bounded the import ({elapsed:?}); a hung plex would have taken {PLEX_STALL:?}",
    );
    storage.close().await;
}

struct StagedMovie {
    client: FakeDownloadClient,
    movie_id: i64,
    // The library root, removed on drop.
    _library: TempDir,
    // The download directory, removed on drop.
    _download: TempDir,
}

async fn staged_fight_club(storage: &Storage, external_id: &str) -> StagedMovie {
    let library = TempDir::new().expect("library dir");
    let root_path = library.path().to_string_lossy().into_owned();
    let movie_id = seed_movie(storage, &root_path, 550, "Fight Club").await;
    let download = TempDir::new().expect("download dir");
    let release_dir = download
        .path()
        .join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX");
    std::fs::create_dir_all(&release_dir).expect("mkdir");
    std::fs::write(
        release_dir.join("Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv"),
        b"the movie bytes",
    )
    .expect("write media");
    let client =
        FakeDownloadClient::completed(external_id, "Fight Club", download.path().to_path_buf());
    StagedMovie {
        client,
        movie_id,
        _library: library,
        _download: download,
    }
}

#[tokio::test]
async fn a_movie_whose_library_file_name_runs_to_239_bytes_imports() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // 216 bytes of title; the file name `<title> (1999) WEBDL-1080p.mkv` is 239.
    let title = "交響曲第九番ニ短調".repeat(8);
    assert_eq!(216, title.len());
    let movie_id = seed_movie(&storage, &root_path, 550, &title).await;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join("Symphony.No.9.1999.1080p.WEB-DL.x264-FLUX");
    std::fs::create_dir_all(&release_dir).expect("mkdir");
    std::fs::write(
        release_dir.join("Symphony.No.9.1999.1080p.WEB-DL.x264-FLUX.mkv"),
        b"the movie bytes",
    )
    .expect("write media");
    let client = FakeDownloadClient::completed("hash-long", "Symphony", dl.path().to_path_buf());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let result = pipeline
        .on_download_complete(
            &client,
            "hash-long",
            &MatchHint {
                movie_id: Some(movie_id),
                grab_id: None,
            },
            at(5_000),
        )
        .await;

    let landed = result
        .as_ref()
        .ok()
        .and_then(|outcomes| match outcomes.as_slice() {
            [ImportOutcome::Imported { file }] => Some(PathBuf::from(&file.path)),
            _ => None,
        });
    assert!(
        landed.as_ref().is_some_and(|path| path.exists()),
        "a 239-byte file name is within the 255-byte limit and imports: {result:?}"
    );
    storage.close().await;
}

const HELD: &str = "held";
const PICKED: &str = "picked";
const BY_HAND: GrabbedBy = GrabbedBy::Operator { episode_id: None };

// A movie of the seeded profile (Blu-ray 1080p, its cutoff, before WEB-DL
// 1080p before WEB-DL 720p) in a library of its own.
struct HeldMovie {
    storage: Storage,
    movie_id: i64,
    adoptions: AdoptionLock,
    library: TempDir,
    _db: TempDir,
}

impl HeldMovie {
    async fn seed() -> Self {
        let TestStorage { storage, dir } = storage().await;
        let library = TempDir::new().expect("library dir");
        let movie_id = seed_movie(&storage, &library.path().to_string_lossy(), 949, "Heat").await;
        Self {
            storage,
            movie_id,
            adoptions: AdoptionLock::default(),
            library,
            _db: dir,
        }
    }

    async fn hold(&self, name: &str, tier: QualityTier) {
        let path = self.library.path().join("Heat (1999)").join(name);
        mkv(&path, HELD);
        self.storage
            .movie_files()
            .insert(&movie_file(
                self.movie_id,
                path.display().to_string(),
                10,
                tier,
                at(1),
            ))
            .await
            .expect("the held row");
    }

    async fn import(
        &self,
        release: &str,
        by: GrabbedBy,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        let grab_id = self.grab(release, by).await;
        self.import_grab(grab_id, release).await
    }

    // A grab for the movie, made after every file `hold` records.
    async fn grab(&self, release: &str, by: GrabbedBy) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: self.movie_id,
                }),
                by,
                ..test_util::new_grab("rid", release, 10)
            })
            .await
            .expect("the grab")
            .id
    }

    async fn import_grab(
        &self,
        grab_id: i64,
        release: &str,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        let (bus, _disp) = common::quiet_bus();
        self.import_copy(&bus, Some(grab_id), release, PICKED).await
    }

    // The import of `release`, whose file ends in `tag`, behind `grab_id`; a
    // download with no grab finds its movie by its title.
    async fn import_copy(
        &self,
        bus: &EventBus,
        grab_id: Option<i64>,
        release: &str,
        tag: &str,
    ) -> Result<Vec<ImportOutcome>, ImportError> {
        let download = TempDir::new().expect("download dir");
        mkv(download.path().join(format!("{release}.mkv")), tag);
        let client = FakeDownloadClient::completed("heat", release, download.path().to_path_buf());
        ImportPipeline::new(&self.storage, bus, &[], self.adoptions.clone())
            .measured_by(Some(common::lengths()))
            .on_download_complete(
                &client,
                "heat",
                &MatchHint {
                    movie_id: grab_id.map(|_grab| self.movie_id),
                    grab_id,
                },
                at(100),
            )
            .await
    }

    async fn state(&self) -> MovieState {
        let folder = self.library.path().join("Heat (1999)");
        let below = |path: &str| {
            Path::new(path)
                .strip_prefix(&folder)
                .expect("a file of the movie's folder")
                .display()
                .to_string()
        };
        let mut recorded: Vec<(String, QualityTier)> = self
            .storage
            .movie_files()
            .by_movie(self.movie_id)
            .await
            .expect("the movie's files")
            .into_iter()
            .map(|file| (below(&file.path), file.quality))
            .collect();
        recorded.sort();
        let settled: Vec<(String,)> = sqlx::query_as(
            "SELECT reason FROM activity_event
              WHERE kind = 'copy_settled' AND subject_kind = 'movie' AND subject_id = ?1
              ORDER BY id",
        )
        .bind(self.movie_id)
        .fetch_all(self.storage.pool().read())
        .await
        .expect("the settle events");
        MovieState {
            recorded,
            on_disk: tagged_files(&folder)
                .into_iter()
                .map(|(path, tag)| (below(&path), tag))
                .collect(),
            history: self
                .storage
                .movie_history()
                .by_movie(self.movie_id)
                .await
                .expect("the movie's history")
                .into_iter()
                .map(|row| row.event)
                .collect(),
            settled: settled.into_iter().map(|(reason,)| reason).collect(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MovieState {
    recorded: Vec<(String, QualityTier)>,
    // Every file below the movie's folder, a staged copy included, and whether
    // it holds the held or the picked bytes.
    on_disk: Vec<(String, &'static str)>,
    history: Vec<MovieHistoryKind>,
    settled: Vec<String>,
}

impl MovieState {
    fn holding(files: &[(&str, QualityTier, &'static str)]) -> Self {
        Self {
            recorded: files
                .iter()
                .map(|(name, tier, _tag)| ((*name).to_owned(), *tier))
                .collect(),
            on_disk: files
                .iter()
                .map(|(name, _tier, tag)| ((*name).to_owned(), *tag))
                .collect(),
            history: Vec::new(),
            settled: Vec::new(),
        }
    }

    fn landed_as(self, history: MovieHistoryKind, settled: &[&str]) -> Self {
        Self {
            history: vec![history],
            settled: settled.iter().map(|reason| (*reason).to_owned()).collect(),
            ..self
        }
    }
}

#[tokio::test]
async fn a_picked_copy_of_the_same_quality_takes_the_held_files_name() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(name, QualityTier::WebDl1080p).await;

    let outcomes = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("the pick lands");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { file }]
            if file.size_bytes == std::fs::metadata(&file.path).expect("the landed file").len()
                && file.grab_id.is_some()),
        "the pick is imported, linked to its grab at its own size: {outcomes:?}",
    );
    assert_eq!(
        MovieState::holding(&[(name, QualityTier::WebDl1080p, PICKED)])
            .landed_as(MovieHistoryKind::Imported, &["replaced"]),
        movie.state().await,
        "the picked copy lies at the held file's name, with no staged copy left",
    );
}

#[tokio::test]
async fn a_picked_copy_waits_for_a_running_settle_before_it_replaces_anything() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(name, QualityTier::WebDl1080p).await;
    let settling = movie.adoptions.turn().await;
    let mut import = std::pin::pin!(movie.import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND));

    let finished = common::finishes_unheld(import.as_mut()).await;
    let meanwhile = movie.state().await;
    drop(settling);
    import.await.expect("the pick lands");

    assert_eq!(
        (
            false,
            MovieState::holding(&[(name, QualityTier::WebDl1080p, HELD)]),
            vec![(name.to_owned(), PICKED)],
        ),
        (finished, meanwhile, movie.state().await.on_disk),
        "nothing is staged, recorded or replaced while a settle holds the turn",
    );
}

#[tokio::test]
async fn an_automatic_copy_of_the_same_quality_is_refused_and_recorded_nowhere() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(name, QualityTier::WebDl1080p).await;
    let release = "Heat.1999.1080p.WEB-DL.x264-GRP";
    let grab_id = movie.grab(release, GrabbedBy::Cider).await;
    let capture = conflicts::capture().await;

    let refused = movie
        .import_copy(&capture.bus, Some(grab_id), release, PICKED)
        .await;
    capture
        .bus
        .publish(Event::MediaImportConflict(MediaImportConflict {
            movie_id: movie.movie_id,
            tmdb_id: TmdbId::try_from(949_u32).expect("tmdb"),
            title: "Heat".to_owned(),
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert!(
        matches!(
            refused,
            Err(ImportError::NotAnUpgrade {
                candidate: QualityTier::WebDl1080p,
                existing: QualityTier::WebDl1080p,
                ..
            })
        ),
        "a copy no better than the held file is refused under that file's name too: {refused:?}",
    );
    assert_eq!(
        (
            MovieState::holding(&[(name, QualityTier::WebDl1080p, HELD)]),
            vec![conflicts::SENTINEL.to_owned()],
        ),
        (
            movie.state().await,
            conflicts::destinations(&capture.server).await
        ),
        "the held file stays, with no history row and no conflict event",
    );
}

#[tokio::test]
async fn a_copy_of_the_quality_held_at_the_cutoff_is_refused_for_the_cutoff() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) Bluray-1080p.mkv";
    movie.hold(name, QualityTier::BluRay1080p).await;

    let refused = movie
        .import("Heat.1999.1080p.BluRay.x264-GRP", GrabbedBy::Cider)
        .await;

    assert!(
        matches!(
            refused,
            Err(ImportError::CutoffSatisfied {
                candidate: QualityTier::BluRay1080p,
                existing: QualityTier::BluRay1080p,
                cutoff: QualityTier::BluRay1080p,
                ..
            })
        ),
        "the held file meets the cutoff: {refused:?}",
    );
    assert_eq!(
        MovieState::holding(&[(name, QualityTier::BluRay1080p, HELD)]),
        movie.state().await,
        "the held file stays, with no history row",
    );
}

#[tokio::test]
async fn a_download_with_no_grab_under_the_held_file_s_name_is_a_conflict_recorded_once() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(name, QualityTier::WebDl1080p).await;
    let (bus, _disp) = common::quiet_bus();

    for poll in ["first", "second"] {
        let outcomes = movie
            .import_copy(&bus, None, "Heat.1999.1080p.WEB-DL.x264-GRP", PICKED)
            .await
            .expect("a conflict is an outcome");
        assert!(
            matches!(outcomes.as_slice(), [ImportOutcome::Conflict { .. }]),
            "no grab is there to end on the {poll} poll: {outcomes:?}",
        );
    }

    assert_eq!(
        MovieState::holding(&[(name, QualityTier::WebDl1080p, HELD)])
            .landed_as(MovieHistoryKind::Failed, &[]),
        movie.state().await,
        "one history line tells of the download, and the held file stays",
    );
}

#[tokio::test]
async fn a_refused_copy_whose_name_a_file_no_row_records_holds_is_a_conflict() {
    let movie = HeldMovie::seed().await;
    let better = "Heat (1999) Bluray-1080p.mkv";
    movie.hold(better, QualityTier::BluRay1080p).await;
    let taken = "Heat (1999) WEBDL-1080p.mkv";
    mkv(
        movie.library.path().join("Heat (1999)").join(taken),
        "another file",
    );
    let release = "Heat.1999.1080p.WEB-DL.x264-GRP";
    let grab_id = movie.grab(release, GrabbedBy::Cider).await;

    for poll in ["first", "second"] {
        let outcomes = movie
            .import_grab(grab_id, release)
            .await
            .expect("a conflict is an outcome");
        assert!(
            matches!(outcomes.as_slice(), [ImportOutcome::Conflict { .. }]),
            "a file cider has no record of is told of on the {poll} poll: {outcomes:?}",
        );
    }

    assert_eq!(
        MovieState {
            recorded: vec![(better.to_owned(), QualityTier::BluRay1080p)],
            on_disk: vec![(better.to_owned(), HELD), (taken.to_owned(), "another")],
            history: vec![MovieHistoryKind::Failed],
            settled: Vec::new(),
        },
        movie.state().await,
        "neither file is touched and the conflict is recorded once",
    );
}

#[tokio::test]
async fn a_refused_copy_whose_name_another_movie_s_file_holds_is_a_conflict() {
    let movie = HeldMovie::seed().await;
    let taken = "Heat (1999) WEBDL-1080p.mkv";
    let other = seed_movie(
        &movie.storage,
        &movie.library.path().join("other").to_string_lossy(),
        551,
        "Zardoz",
    )
    .await;
    movie.hold(taken, QualityTier::WebDl1080p).await;
    sqlx::query("UPDATE movie_files SET movie_id = ?1")
        .bind(other)
        .execute(movie.storage.pool().write())
        .await
        .expect("record the file on the other movie");
    let better = "Heat (1999) Bluray-1080p.mkv";
    movie.hold(better, QualityTier::BluRay1080p).await;
    let release = "Heat.1999.1080p.WEB-DL.x264-GRP";
    let grab_id = movie.grab(release, GrabbedBy::Cider).await;

    for poll in ["first", "second"] {
        let outcomes = movie
            .import_grab(grab_id, release)
            .await
            .expect("a conflict is an outcome");
        assert!(
            matches!(outcomes.as_slice(), [ImportOutcome::Conflict { .. }]),
            "another movie's file is told of on the {poll} poll: {outcomes:?}",
        );
    }

    assert_eq!(
        (
            MovieState {
                recorded: vec![(better.to_owned(), QualityTier::BluRay1080p)],
                on_disk: vec![(better.to_owned(), HELD), (taken.to_owned(), HELD)],
                history: vec![MovieHistoryKind::Failed],
                settled: Vec::new(),
            },
            1,
        ),
        (
            movie.state().await,
            recorded_paths(&movie.storage, other).await.len()
        ),
        "both movies keep their file and row, and the conflict is recorded once",
    );
}

#[tokio::test]
async fn a_picked_copy_ranked_lower_replaces_the_held_file_and_reads_imported() {
    let movie = HeldMovie::seed().await;
    movie
        .hold("Heat (1999) Bluray-1080p.mkv", QualityTier::BluRay1080p)
        .await;
    movie
        .storage
        .movies()
        .set_monitored(movie.movie_id, false)
        .await
        .expect("the movie at its cutoff is unmonitored");

    let outcomes = movie
        .import("Heat.1999.720p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("the pick lands");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { .. }]),
        "a copy the profile ranks lower never reads as an upgrade: {outcomes:?}",
    );
    assert_eq!(
        (
            MovieState::holding(&[("Heat (1999) WEBDL-720p.mkv", QualityTier::WebDl720p, PICKED)])
                .landed_as(MovieHistoryKind::Imported, &["replaced"]),
            false,
        ),
        (
            movie.state().await,
            load_movie(&movie.storage, movie.movie_id).await.monitored
        ),
        "the pick replaces the file at the cutoff and changes no monitoring",
    );
}

#[tokio::test]
async fn a_picked_better_copy_reads_upgraded() {
    let movie = HeldMovie::seed().await;
    movie
        .hold("Heat (1999) WEBDL-720p.mkv", QualityTier::WebDl720p)
        .await;

    let outcomes = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("the pick lands");

    assert!(
        matches!(
            outcomes.as_slice(),
            [ImportOutcome::Upgraded {
                previous_quality: QualityTier::WebDl720p,
                ..
            }]
        ),
        "a pick cider would have taken itself is an upgrade: {outcomes:?}",
    );
    assert_eq!(
        MovieState::holding(&[(
            "Heat (1999) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
            PICKED
        )])
        .landed_as(MovieHistoryKind::Upgraded, &["replaced"]),
        movie.state().await,
        "the pick took the place of the held file",
    );
}

#[tokio::test]
async fn a_picked_copy_replaces_the_held_file_while_the_profile_allows_no_upgrade() {
    let movie = HeldMovie::seed().await;
    movie
        .hold("Heat (1999) WEBDL-720p.mkv", QualityTier::WebDl720p)
        .await;
    sqlx::query("UPDATE quality_profiles SET upgrade_allowed = 0")
        .execute(movie.storage.pool().write())
        .await
        .expect("switch upgrades off");

    movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("the pick lands");

    assert_eq!(
        MovieState::holding(&[(
            "Heat (1999) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
            PICKED
        )])
        .landed_as(MovieHistoryKind::Imported, &["replaced"]),
        movie.state().await,
        "the pick lands, and is no upgrade while the profile allows none",
    );
}

#[tokio::test]
async fn a_picked_copy_replaces_every_held_file_but_one_in_an_extras_folder() {
    let movie = HeldMovie::seed().await;
    movie
        .hold("Heat (1999) WEBDL-1080p.mkv", QualityTier::WebDl1080p)
        .await;
    // The profile does not list 2160p.
    movie
        .hold("Heat (1999) WEBDL-2160p.mkv", QualityTier::WebDl2160p)
        .await;
    movie
        .hold("Featurettes/The Making 1080p.mkv", QualityTier::Unknown)
        .await;

    let outcomes = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("the pick lands");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { .. }]),
        "the pick lands as imported: {outcomes:?}",
    );
    assert_eq!(
        MovieState::holding(&[
            (
                "Featurettes/The Making 1080p.mkv",
                QualityTier::Unknown,
                HELD
            ),
            (
                "Heat (1999) WEBDL-1080p.mkv",
                QualityTier::WebDl1080p,
                PICKED
            ),
        ])
        .landed_as(MovieHistoryKind::Imported, &["replaced", "replaced"]),
        movie.state().await,
        "the file at the pick's name and the one of a quality the profile does not list both \
         go, and the extra stays",
    );
}

#[tokio::test]
async fn a_picked_copy_whose_record_fails_leaves_the_held_file_and_no_staged_copy() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(name, QualityTier::WebDl1080p).await;
    sqlx::query(
        "CREATE TRIGGER refuse_history BEFORE INSERT ON movie_history
         BEGIN SELECT RAISE(ABORT, 'history refused'); END",
    )
    .execute(movie.storage.pool().write())
    .await
    .expect("fail the import's record");

    let refused = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await;

    assert!(
        matches!(refused, Err(ImportError::Storage(_))),
        "the failed record fails the import: {refused:?}",
    );
    assert_eq!(
        MovieState::holding(&[(name, QualityTier::WebDl1080p, HELD)]),
        movie.state().await,
        "the held file keeps its bytes and its row, and no staged copy is left beside it",
    );
}

#[tokio::test]
async fn a_picked_copy_under_another_name_whose_record_fails_leaves_the_held_file() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-2160p.mkv";
    movie.hold(name, QualityTier::WebDl2160p).await;
    sqlx::query(
        "CREATE TRIGGER refuse_history BEFORE INSERT ON movie_history
         BEGIN SELECT RAISE(ABORT, 'history refused'); END",
    )
    .execute(movie.storage.pool().write())
    .await
    .expect("fail the import's record");

    let refused = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await;

    assert!(
        matches!(refused, Err(ImportError::Storage(_))),
        "the failed record fails the import: {refused:?}",
    );
    let state = movie.state().await;
    assert_eq!(
        (
            vec![(name.to_owned(), QualityTier::WebDl2160p)],
            vec![
                ("Heat (1999) WEBDL-1080p.mkv".to_owned(), PICKED),
                (name.to_owned(), HELD),
            ],
        ),
        (state.recorded, state.on_disk),
        "the held file keeps its bytes and its row beside the copy the next pass takes over",
    );
}

#[tokio::test]
async fn an_older_pick_of_a_movie_that_ends_later_leaves_the_newer_pick_s_file() {
    let newer = "Heat.1999.1080p.WEB-DL.x264-GRP";
    for older in [
        "Heat.1999.720p.WEB-DL.x264-GRP",
        // The newer one's quality, so its file has the same name.
        "Heat.1999.1080p.WEB-DL.x264-OTHER",
    ] {
        let movie = HeldMovie::seed().await;
        let (bus, _disp) = common::quiet_bus();
        let older_grab = movie.grab(older, BY_HAND).await;
        let newer_grab = movie.grab(newer, BY_HAND).await;
        movie
            .import_grab(newer_grab, newer)
            .await
            .expect("the newer pick lands first");

        let refused = movie
            .import_copy(&bus, Some(older_grab), older, "the older pick")
            .await;

        assert!(
            matches!(refused, Err(ImportError::NotAnUpgrade { .. })),
            "the older pick {older} no longer speaks for the movie: {refused:?}",
        );
        assert_eq!(
            MovieState::holding(&[(
                "Heat (1999) WEBDL-1080p.mkv",
                QualityTier::WebDl1080p,
                PICKED
            )])
            .landed_as(MovieHistoryKind::Imported, &[]),
            movie.state().await,
            "the latest decision wins over {older}, which leaves no history row",
        );
    }
}

#[tokio::test]
async fn a_movie_file_that_came_after_the_pick_keeps_the_gate() {
    let movie = HeldMovie::seed().await;
    let release = "Heat.1999.720p.WEB-DL.x264-GRP";
    let grab_id = movie.grab(release, BY_HAND).await;
    let later = "Heat (1999) WEBDL-1080p.mkv";
    movie.hold(later, QualityTier::WebDl1080p).await;
    sqlx::query("UPDATE movie_files SET added_at = 11")
        .execute(movie.storage.pool().write())
        .await
        .expect("the file is taken in after the pick");

    let refused = movie.import_grab(grab_id, release).await;

    assert!(
        matches!(refused, Err(ImportError::NotAnUpgrade { .. })),
        "the operator picked before that file was there: {refused:?}",
    );
    assert_eq!(
        MovieState::holding(&[(later, QualityTier::WebDl1080p, HELD)]),
        movie.state().await,
        "the later file stays as it was",
    );
}

#[tokio::test]
async fn a_movie_landing_stopped_before_its_rename_is_finished_by_the_next_pass() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    let release = "Heat.1999.1080p.WEB-DL.x264-GRP";
    movie.hold(name, QualityTier::WebDl1080p).await;
    let grab_id = movie.grab(release, BY_HAND).await;
    let sized = movie.library.path().join("the source");
    mkv(&sized, PICKED);
    let size = std::fs::metadata(&sized).expect("the source's size").len();
    sqlx::query("UPDATE movie_files SET grab_id = ?1, size_bytes = ?2")
        .bind(grab_id)
        .bind(i64::try_from(size).expect("a small file"))
        .execute(movie.storage.pool().write())
        .await
        .expect("the pick is recorded and its file never took the name");
    std::fs::File::options()
        .write(true)
        .open(movie.library.path().join("Heat (1999)").join(name))
        .expect("the held file opens")
        .set_modified(SystemTime::UNIX_EPOCH)
        .expect("the held file is older than its new row");

    let outcomes = movie
        .import_grab(grab_id, release)
        .await
        .expect("the next pass finishes the landing");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Imported { .. }]),
        "the finished landing is told like any: {outcomes:?}",
    );
    assert_eq!(
        MovieState::holding(&[(name, QualityTier::WebDl1080p, PICKED)]),
        movie.state().await,
        "the picked file takes the name under the row it already had",
    );
}

#[tokio::test]
async fn a_picked_copy_never_takes_a_name_its_movie_does_not_record() {
    let movie = HeldMovie::seed().await;
    movie
        .hold("Heat (1999) WEBDL-720p.mkv", QualityTier::WebDl720p)
        .await;
    let taken = "Heat (1999) WEBDL-1080p.mkv";
    mkv(
        movie.library.path().join("Heat (1999)").join(taken),
        "another file",
    );

    let outcomes = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("a conflict is an outcome");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Conflict { .. }]),
        "a file no row records keeps its name: {outcomes:?}",
    );
    assert_eq!(
        vec![
            (taken.to_owned(), "another"),
            ("Heat (1999) WEBDL-720p.mkv".to_owned(), HELD),
        ],
        movie.state().await.on_disk,
        "neither the unrecorded file nor the held one is touched",
    );
}

#[tokio::test]
async fn a_picked_copy_never_takes_a_name_another_movie_records() {
    let movie = HeldMovie::seed().await;
    let name = "Heat (1999) WEBDL-1080p.mkv";
    let other = seed_movie(
        &movie.storage,
        &movie.library.path().join("other").to_string_lossy(),
        551,
        "Zardoz",
    )
    .await;
    movie.hold(name, QualityTier::WebDl1080p).await;
    sqlx::query("UPDATE movie_files SET movie_id = ?1")
        .bind(other)
        .execute(movie.storage.pool().write())
        .await
        .expect("record the file on the other movie");

    let outcomes = movie
        .import("Heat.1999.1080p.WEB-DL.x264-GRP", BY_HAND)
        .await
        .expect("a conflict is an outcome");

    assert!(
        matches!(outcomes.as_slice(), [ImportOutcome::Conflict { .. }]),
        "another movie's file keeps its name: {outcomes:?}",
    );
    assert_eq!(
        (vec![(name.to_owned(), HELD)], 1),
        (
            movie.state().await.on_disk,
            recorded_paths(&movie.storage, other).await.len()
        ),
        "the other movie keeps its file and its row",
    );
}

fn tagged_files(folder: &Path) -> Vec<(String, &'static str)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("the folder lists") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("the file reads");
                let tag = [HELD, PICKED]
                    .into_iter()
                    .find(|tag| bytes.ends_with(tag.as_bytes()))
                    .unwrap_or("another");
                found.push((path.display().to_string(), tag));
            }
        }
    }
    found.sort();
    found
}
