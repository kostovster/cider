#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use wiremock::MockServer;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::{
    EpisodeFile, EpisodeHistory, EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType,
    ProfileLanguage, QualityProfile, QualityTier, Series, SeriesAlias, SeriesStatus, TvdbId,
};
use cider_events::{EpisodeImportConflict, Event, EventBus};
use cider_http::test_util;
use cider_import::tv::{HeldFileKept, SeriesGrab, TvImportOutcome, TvImportPipeline};
use cider_import::{AdoptionLock, ImportError};
use cider_mediaserver::{JellyfinClient, JellyfinConfig, LibraryNotifier};
use cider_storage::test_util::{TestStorage, at, episode_file, storage};
use cider_storage::{
    AliasWrite, GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewQualityProfile, NewRootFolder,
    NewSeason, NewSeries, Storage,
};
use cider_test_support::{FakeDownloadClient, scan_fixture};

use self::common::conflicts;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

// The `ItemId` of the one TV library [`jellyfin_server`] lists.
const JELLYFIN_SHOWS_ID: &str = "a656b907eb3a73532e40e44b968d0225";

struct SeededSeries {
    series_id: i64,
}

async fn seed_series(
    storage: &Storage,
    root_path: &str,
    tvdb: u32,
    title: &str,
    season: u16,
    episode_numbers: &[u16],
) -> SeededSeries {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "HD".to_owned(),
                media_type: MediaType::Tv,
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
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(tvdb).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: title.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("series");
    let season_row = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: season,
            monitored: true,
        })
        .await
        .expect("season");
    for &number in episode_numbers {
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season_row.id,
                number,
                absolute_number: Some(number),
                title: Some(format!("Episode {number}")),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("episode");
    }
    SeededSeries {
        series_id: series.id,
    }
}

// The returned `content_path` is the torrent's own release directory (`<base>/<name>`) — what the download client reports as `content_path` for a multi-file torrent.
fn staged_download(name: &str, files: &[&str]) -> (TempDir, PathBuf) {
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join(name);
    std::fs::create_dir_all(&release_dir).expect("mkdir");
    for file in files {
        std::fs::write(release_dir.join(file), format!("bytes of {file}")).expect("write media");
    }
    (dl, release_dir)
}

// A Matroska file stating a 45-minute length, its bytes told apart by `tag`,
// so an upgrade judges it the same content as another such file.
fn write_video(path: &Path, tag: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut bytes =
        cider_test_support::media_files::mkv(Duration::from_mins(45)).expect("an mkv header");
    bytes.extend_from_slice(tag.as_bytes());
    std::fs::write(path, bytes).expect("write video");
}

// A download whose files are videos of one length, as `write_video` writes them.
fn staged_video_download(name: &str, files: &[&str]) -> (TempDir, PathBuf) {
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join(name);
    for file in files {
        write_video(&release_dir.join(file), file);
    }
    (dl, release_dir)
}

// Set season `season` of `series_id` monitored or not, leaving its episodes'
// own flags alone — the season switch without its cascade, i.e. the state the
// per-episode switch leaves behind.
async fn set_season_monitored(storage: &Storage, series_id: i64, season: u16, monitored: bool) {
    let season_id = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")
        .into_iter()
        .find(|row| row.number == season)
        .expect("season present")
        .id;
    sqlx::query("UPDATE seasons SET monitored = ?2 WHERE id = ?1")
        .bind(season_id)
        .bind(monitored)
        .execute(storage.pool().write())
        .await
        .expect("set season monitored");
}

async fn episode_id(storage: &Storage, series_id: i64, season: u16, number: u16) -> i64 {
    let seasons = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons");
    let season_row = seasons
        .into_iter()
        .find(|row| row.number == season)
        .expect("season present");
    storage
        .episodes()
        .by_season_and_number(season_row.id, number)
        .await
        .expect("episode lookup")
        .expect("episode present")
        .id
}

#[tokio::test]
async fn single_episode_imports_one_file_one_attachment_one_history_one_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv"), "sample.mkv"]);
    let client = FakeDownloadClient::completed("hash-1", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-1", None, at(5_000))
        .await
        .expect("import");

    assert_eq!(1, outcomes.len(), "only the episode file, not the sample");
    let TvImportOutcome::Imported { file, episode_ids } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert_eq!(1, episode_ids.len(), "one episode attachment");
    assert_eq!(Some(QualityTier::WebDl1080p), file.quality);
    let expected = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    assert_eq!(expected, file.path, "Sonarr-standard path");
    assert!(PathBuf::from(&file.path).exists(), "file landed on disk");

    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;
    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "one file attached to the episode");
    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("history");
    assert_eq!(1, history.len());
    assert_eq!(EpisodeHistoryKind::Imported, history[0].kind);
    storage.close().await;
}

#[tokio::test]
async fn an_episode_whose_names_carry_no_tier_lands_with_no_stored_quality() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let release = "Breaking.Bad.S03E07.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-untiered", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-untiered", None, at(5_000))
        .await
        .expect("import");

    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;
    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("history");
    assert_eq!(
        (vec![None], vec![(EpisodeHistoryKind::Imported, None)]),
        (
            files
                .into_iter()
                .map(|file| file.quality)
                .collect::<Vec<_>>(),
            history
                .into_iter()
                .map(|row| (row.kind, row.quality))
                .collect::<Vec<_>>(),
        ),
        "an unclassified tier is stored as no quality on the file and its history: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn season_pack_of_two_files_lands_two_files_and_two_histories() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;

    // A season pack: one download holding two single-episode files.
    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("import");
    assert_eq!(2, outcomes.len(), "two episode files import");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, TvImportOutcome::Imported { .. })),
        "both files imported: {outcomes:?}",
    );

    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len()
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep8)
            .await
            .expect("e8")
            .len()
    );
    assert_eq!(
        1,
        storage
            .episode_history()
            .by_episode(ep7)
            .await
            .expect("h7")
            .len()
    );
    assert_eq!(
        1,
        storage
            .episode_history()
            .by_episode(ep8)
            .await
            .expect("h8")
            .len()
    );
    storage.close().await;
}

#[tokio::test]
async fn multi_episode_file_attaches_one_file_to_two_episodes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;

    // A true multi-episode file: S03E07E08 in one .mkv.
    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-multi", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-multi", None, at(5_000))
        .await
        .expect("import");
    assert_eq!(1, outcomes.len());
    let TvImportOutcome::Imported { file, episode_ids } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert_eq!(2, episode_ids.len(), "one file attached to two episodes");
    assert!(
        file.path
            .ends_with("Breaking Bad - S03E07-E08 WEBDL-1080p.mkv"),
        "multi-episode naming: {}",
        file.path,
    );

    // The same file is returned for BOTH episodes (one row, two links).
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    let for_7 = storage.episode_files().for_episode(ep7).await.expect("e7");
    let for_8 = storage.episode_files().for_episode(ep8).await.expect("e8");
    assert_eq!(1, for_7.len());
    assert_eq!(1, for_8.len());
    assert_eq!(
        for_7[0].id, for_8[0].id,
        "the same file backs both episodes"
    );
    assert_eq!(
        1,
        storage
            .episode_history()
            .by_episode(ep7)
            .await
            .expect("h7")
            .len()
    );
    assert_eq!(
        1,
        storage
            .episode_history()
            .by_episode(ep8)
            .await
            .expect("h8")
            .len()
    );
    storage.close().await;
}

#[tokio::test]
async fn special_lands_under_specials_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 0, &[1]).await;

    let release = "Breaking.Bad.S00E01.720p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-special", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-special", None, at(5_000))
        .await
        .expect("import");
    let TvImportOutcome::Imported { file, .. } = &outcomes[0] else {
        panic!("expected Imported, got {:?}", outcomes[0]);
    };
    assert!(
        file.path.contains("/Breaking Bad/Specials/"),
        "a season-0 file lands under Specials/: {}",
        file.path,
    );
    storage.close().await;
}

#[tokio::test]
async fn upgrade_replaces_old_file_deletes_it_and_writes_upgraded_history() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;

    // Pre-seed an existing WebDl_720p file on disk + attached to the episode.
    let old_path = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv"
    );
    write_video(Path::new(&old_path), "old 720p");
    let old_file = storage
        .episode_files()
        .create(&episode_file(
            old_path.clone(),
            14,
            Some(QualityTier::WebDl720p),
            None,
            at(100),
        ))
        .await
        .expect("old file");
    storage
        .episode_files()
        .attach(old_file.id, &[ep])
        .await
        .expect("attach old");

    // Incoming WebDl_1080p for the same episode.
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_video_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-upgrade", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "hash-upgrade", None, at(6_000))
        .await
        .expect("import");
    let TvImportOutcome::Upgraded {
        file,
        previous_quality,
        ..
    } = &outcomes[0]
    else {
        panic!("expected Upgraded, got {:?}", outcomes[0]);
    };
    assert_eq!(Some(QualityTier::WebDl1080p), file.quality);
    assert_eq!(Some(QualityTier::WebDl720p), *previous_quality);

    // The old file is deleted from disk, the episode now has only the new file
    // (a single attached row at the new path), and an Upgraded history row
    // exists. (Rowid is not asserted — SQLite reuses the freed rowid for the new
    // INSERT, so identity is checked by path/quality, not by id.)
    assert!(
        !PathBuf::from(&old_path).exists(),
        "the replaced file is deleted from disk after the upgrade",
    );
    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    assert_eq!(1, files.len(), "only the new file remains attached");
    assert_eq!(Some(QualityTier::WebDl1080p), files[0].quality);
    assert_eq!(file.path, files[0].path, "the new file is the one attached");
    assert_ne!(old_path, files[0].path, "the old 720p path is gone");
    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.kind == EpisodeHistoryKind::Upgraded),
        "an Upgraded history row was written: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn no_matching_series_is_skipped_for_the_movie_pipeline() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // Seed a DIFFERENT series so nothing matches the release title.
    seed_series(&storage, &root_path, 81189, "The Wire", 1, &[1]).await;

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-nomatch", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-nomatch", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(&outcomes[0], TvImportOutcome::NoSeriesMatch { .. }),
        "a non-matching download is left for the movie pipeline: {outcomes:?}",
    );
    storage.close().await;
}

// Monitoring is leaf-owned: acquisition hunts an episode whose own
// flag is on even while its season's is off, so the import must take the file
// too.
#[tokio::test]
async fn an_episode_monitored_while_its_season_is_not_imports() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    set_season_monitored(&storage, seeded.series_id, 3, false).await;

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-leaf", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-leaf", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { .. }]),
        "a monitored episode imports whatever its season's flag: {outcomes:?}",
    );
    storage.close().await;
}

// The same leaf rule the other way: an episode switched off takes no file from a
// download no grab vouches for, even inside a monitored season.
#[tokio::test]
async fn an_unmonitored_episode_takes_no_file_from_an_untargeted_download() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    storage
        .episodes()
        .set_monitored(ep7, false)
        .await
        .expect("unmonitor E07");

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-off", release, content_path.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-off", None, at(5_000))
        .await
        .expect("import");
    assert_eq!(
        vec![TvImportOutcome::NotWanted {
            series_id: seeded.series_id,
            tag: "S03E07".to_owned(),
            source: content_path
                .join(format!("{release}.mkv"))
                .display()
                .to_string(),
        }],
        outcomes,
        "an unmonitored episode no grab covered is not wanted",
    );
    assert!(
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("files")
            .is_empty(),
        "nothing landed for the unmonitored episode",
    );
    storage.close().await;
}

// A grab's coverage is intent of its own: the picker's pick imports for an
// episode nobody monitors, in a series nothing else would match.
#[tokio::test]
async fn an_episode_its_grab_covered_imports_though_nothing_is_monitored() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    set_season_monitored(&storage, seeded.series_id, 3, false).await;
    storage
        .episodes()
        .set_monitored(ep7, false)
        .await
        .expect("unmonitor E07");

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-picked", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let grab = SeriesGrab {
        grab_id: series_grab(&storage, seeded.series_id, "hash-picked").await,
        series_id: seeded.series_id,
        covered_episode_ids: BTreeSet::from([ep7]),
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-picked", Some(&grab), at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { .. }]),
        "the covered episode imports: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_span_leaf_import_lands_only_the_wanted_episodes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let season_four = storage
        .seasons()
        .create(&NewSeason {
            series_id: seeded.series_id,
            number: 4,
            monitored: true,
        })
        .await
        .expect("season 4");
    let s04e01 = storage
        .episodes()
        .create(&NewEpisode {
            series_id: seeded.series_id,
            season_id: season_four.id,
            number: 1,
            absolute_number: None,
            title: Some("Box Cutter".to_owned()),
            aired_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("S04E01")
        .id;
    let s03e07 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let s03e08 = episode_id(&storage, seeded.series_id, 3, 8).await;
    for episode in [s03e07, s03e08] {
        storage
            .episodes()
            .set_monitored(episode, false)
            .await
            .expect("unmonitor");
    }

    let release = "Breaking.Bad.S03-S04.1080p.WEB-DL.x264-GROUP";
    let files = [
        "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
        "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        "Breaking.Bad.S04E01.1080p.WEB-DL.x264-GROUP.mkv",
    ];
    let (_dl, content_path) = staged_download(release, &files);
    let client = FakeDownloadClient::completed("hash-span", release, content_path.clone());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let grab = SeriesGrab {
        grab_id: series_grab(&storage, seeded.series_id, "hash-span").await,
        series_id: seeded.series_id,
        covered_episode_ids: BTreeSet::from([s03e08]),
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-span", Some(&grab), at(5_000))
        .await
        .expect("import");

    let mut landed: Vec<i64> = outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            TvImportOutcome::Imported { episode_ids, .. } => Some(episode_ids.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    landed.sort_unstable();
    assert_eq!(
        vec![s03e08, s04e01],
        landed,
        "the covered and the monitored episode land: {outcomes:?}",
    );
    assert!(
        outcomes.contains(&TvImportOutcome::NotWanted {
            series_id: seeded.series_id,
            tag: "S03E07".to_owned(),
            source: content_path.join(files[0]).display().to_string(),
        }),
        "an episode neither monitored nor covered is left in place: {outcomes:?}",
    );
    assert!(
        storage
            .episode_files()
            .for_episode(s03e07)
            .await
            .expect("files")
            .is_empty(),
        "nothing landed for the unwanted episode",
    );
    storage.close().await;
}

// A multi-episode file lands when ONE episode it holds is wanted, attached to
// both — the file is on disk for each of them.
#[tokio::test]
async fn a_multi_episode_file_imports_when_one_of_its_episodes_is_wanted() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    storage
        .episodes()
        .set_monitored(ep8, false)
        .await
        .expect("unmonitor E08");

    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-half", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-half", None, at(5_000))
        .await
        .expect("import");
    let [TvImportOutcome::Imported { episode_ids, .. }] = outcomes.as_slice() else {
        panic!("expected one Imported outcome, got {outcomes:?}");
    };
    assert_eq!(
        2,
        episode_ids.len(),
        "the file is attached to both episodes"
    );
    storage.close().await;
}

// A year written before the marker names which series a release is: a
// same-titled show of another year (the 1963 Doctor Who against a monitored
// 2005 one) must not fall back onto the monitored series once the exact-year
// pass finds nothing.
#[tokio::test]
async fn a_same_titled_series_of_another_year_is_skipped_for_the_movie_pipeline() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // The seeded series first aired in 2008.
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let release = "Breaking.Bad.1990.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-other-year", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-other-year", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(&outcomes[0], TvImportOutcome::NoSeriesMatch { .. }),
        "a series of another year is not the monitored one: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_series_titled_as_a_year_imports_its_episode() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 400_120, "1883", 1, &[1]).await;

    let release = "1883.S01E01.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-year-title", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-year-title", None, at(5_000))
        .await
        .expect("import");
    let episode = episode_id(&storage, seeded.series_id, 1, 1).await;
    let imported: Vec<Option<&[i64]>> = outcomes
        .iter()
        .map(|outcome| match outcome {
            TvImportOutcome::Imported { episode_ids, .. } => Some(episode_ids.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(
        vec![Some(&[episode][..])],
        imported,
        "the release names the series 1883 by its title and lands on its S01E01: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_series_whose_title_holds_a_year_imports_its_grabbed_episode() {
    for release in [
        "Blade.Runner.2099.S01E01.1080p.WEB.H264-CAKES",
        "Blade Runner 2099 S01E01 1080p WEB x265-RMTeam",
        "Blade.Runner.2099.2008.S01E01.1080p.WEB.H264-CAKES",
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let root_path = lib.path().to_string_lossy().into_owned();
        let seeded = seed_series(&storage, &root_path, 424_855, "Blade Runner 2099", 1, &[1]).await;
        let episode = episode_id(&storage, seeded.series_id, 1, 1).await;

        let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
        let client = FakeDownloadClient::completed("hash-title-year", release, content_path);
        let (bus, _disp) = common::quiet_bus();
        let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
        let grab = SeriesGrab {
            grab_id: series_grab(&storage, seeded.series_id, "hash-title-year").await,
            series_id: seeded.series_id,
            covered_episode_ids: BTreeSet::from([episode]),
        };

        let outcomes = pipeline
            .on_download_complete(&client, "hash-title-year", Some(&grab), at(5_000))
            .await
            .expect("import");
        let imported: Vec<Option<&[i64]>> = outcomes
            .iter()
            .map(|outcome| match outcome {
                TvImportOutcome::Imported { episode_ids, .. } => Some(episode_ids.as_slice()),
                _ => None,
            })
            .collect();
        assert_eq!(
            vec![Some(&[episode][..])],
            imported,
            "{release} names the series Blade Runner 2099 and lands on its S01E01: {outcomes:?}",
        );
        storage.close().await;
    }
}

// A year after the marker is the episode's air year, not the series' — it must
// not read as a contradicting series year.
#[tokio::test]
async fn an_air_year_after_the_marker_still_imports_the_episode() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let release = "Breaking Bad S03E07 2010 1080p WEB-DL x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-air-year", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-air-year", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(&outcomes[0], TvImportOutcome::Imported { .. }),
        "the air year after the marker does not contradict the series: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn file_with_no_episode_number_is_skipped() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    // A file with no SxxEyy marker (a stray extra in the download).
    let (_dl, content_path) = staged_download(
        "Breaking.Bad.Season.3.Extras",
        &["Breaking.Bad.behindthescenes.1080p.WEB-DL.mkv"],
    );
    let client = FakeDownloadClient::completed("hash-noep", "extras", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-noep", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(&outcomes[0], TvImportOutcome::NoEpisodeInRelease { .. }),
        "a file with no episode number is skipped, not an error: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn conflict_never_overwrites_and_records_failed_history() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;

    // A pre-existing destination file with DIFFERENT content than the incoming.
    let dest = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, b"a different existing file").expect("write existing");

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-conflict", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-conflict", None, at(5_000))
        .await
        .expect("import");
    assert!(
        matches!(&outcomes[0], TvImportOutcome::Conflict { .. }),
        "an existing destination with different content is a conflict: {outcomes:?}",
    );
    assert_eq!(
        b"a different existing file".to_vec(),
        std::fs::read(&dest).expect("read existing"),
        "the existing file is never overwritten",
    );
    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.kind == EpisodeHistoryKind::Failed),
        "a Failed history row records the conflict: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_repolled_conflict_is_recorded_and_published_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;
    let dest = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, b"a different existing file").expect("write existing");
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-repolled", release, content_path);
    let capture = conflicts::capture().await;
    let pipeline = TvImportPipeline::new(&storage, &capture.bus, &[], AdoptionLock::default());

    for poll in [5_000, 6_000] {
        pipeline
            .on_download_complete(&client, "hash-repolled", None, at(poll))
            .await
            .expect("import");
    }
    capture
        .bus
        .publish(Event::EpisodeImportConflict(EpisodeImportConflict {
            series_id: seeded.series_id,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes: vec![7],
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert_eq!(
        (1, vec![dest, conflicts::SENTINEL.to_owned()]),
        (
            storage
                .episode_history()
                .by_episode(ep)
                .await
                .expect("history")
                .iter()
                .filter(|row| row.kind == EpisodeHistoryKind::Failed)
                .count(),
            conflicts::destinations(&capture.server).await,
        ),
        "two polls of one conflict record one Failed row and publish one event",
    );
    storage.close().await;
}

// The stored error folds the root's double space, so the once check compares the stored text.
#[tokio::test]
async fn a_repolled_conflict_at_a_spaced_destination_is_recorded_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib
        .path()
        .join("tv  library")
        .to_string_lossy()
        .into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;
    let dest = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, b"a different existing file").expect("write existing");
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-repolled", release, content_path);
    let capture = conflicts::capture().await;
    let pipeline = TvImportPipeline::new(&storage, &capture.bus, &[], AdoptionLock::default());

    for poll in [5_000, 6_000] {
        pipeline
            .on_download_complete(&client, "hash-repolled", None, at(poll))
            .await
            .expect("import");
    }
    capture
        .bus
        .publish(Event::EpisodeImportConflict(EpisodeImportConflict {
            series_id: seeded.series_id,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes: vec![7],
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert_eq!(
        (1, vec![dest, conflicts::SENTINEL.to_owned()]),
        (
            storage
                .episode_history()
                .by_episode(ep)
                .await
                .expect("history")
                .iter()
                .filter(|row| row.kind == EpisodeHistoryKind::Failed)
                .count(),
            conflicts::destinations(&capture.server).await,
        ),
        "two polls of a conflict whose stored error is folded record one Failed row and \
         publish one event",
    );
    storage.close().await;
}

#[tokio::test]
async fn recorded_hardlink_reimport_skips_via_inode_fast_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let _seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-rec", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let first = pipeline
        .on_download_complete(&client, "hash-rec", None, at(5_000))
        .await
        .expect("first import");
    let TvImportOutcome::Imported { file, .. } = &first[0] else {
        panic!("expected Imported, got {:?}", first[0]);
    };
    let dest = file.path.clone();
    let dest_before = std::fs::read(&dest).expect("read landed dest");

    // Re-run the same completed download: destination is the hardlinked copy
    // (same inode as the still-seeding source), so the recorded row + inode
    // identity skip it without comparing bytes.
    let second = pipeline
        .on_download_complete(&client, "hash-rec", None, at(6_000))
        .await
        .expect("second import");
    assert!(
        matches!(&second[0], TvImportOutcome::SkippedIdentical { .. }),
        "a recorded hardlinked re-import is an idempotent skip: {:?}",
        second[0],
    );
    assert_eq!(
        dest_before,
        std::fs::read(&dest).expect("read dest after skip"),
        "the skip never touches the destination",
    );
    storage.close().await;
}

// A destination recorded as another episode's file is a conflict even when it holds the download's exact bytes: the download's episode records nothing and the other episode keeps its row.
#[tokio::test]
async fn a_destination_recorded_for_another_episode_is_a_conflict_not_a_skip() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let seventh = episode_id(&storage, seeded.series_id, 3, 7).await;
    let eighth = episode_id(&storage, seeded.series_id, 3, 8).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let source = content_path.join(format!("{release}.mkv"));
    let dest = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    seed_existing_file(&storage, &dest, QualityTier::WebDl1080p, &[eighth]).await;
    std::fs::copy(&source, &dest).expect("copy the download's bytes into place");
    let client = FakeDownloadClient::completed("hash-other-episode", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-other-episode", None, at(5_000))
        .await
        .expect("import");

    assert_eq!(
        (
            vec![TvImportOutcome::Conflict {
                source: source.display().to_string(),
                destination: dest.clone(),
            }],
            Vec::<String>::new(),
            vec![dest],
        ),
        (
            outcomes,
            recorded_paths(&storage, seventh).await,
            recorded_paths(&storage, eighth).await,
        ),
        "the import never takes another episode's file for its own",
    );
    storage.close().await;
}

async fn recorded_paths(storage: &Storage, episode_id: i64) -> Vec<String> {
    storage
        .episode_files()
        .for_episode(episode_id)
        .await
        .expect("episode files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

fn sorted_paths(files: Vec<EpisodeFile>) -> Vec<String> {
    let mut paths: Vec<String> = files.into_iter().map(|file| file.path).collect();
    paths.sort();
    paths
}

async fn seed_existing_file(
    storage: &Storage,
    path: &str,
    quality: QualityTier,
    episode_ids: &[i64],
) -> i64 {
    std::fs::create_dir_all(PathBuf::from(path).parent().expect("parent")).expect("mkdir");
    std::fs::write(path, format!("bytes of {path}")).expect("write existing");
    let file = storage
        .episode_files()
        .create(&episode_file(
            path.to_owned(),
            14,
            Some(quality),
            None,
            at(100),
        ))
        .await
        .expect("existing file row");
    storage
        .episode_files()
        .attach(file.id, episode_ids)
        .await
        .expect("attach existing");
    file.id
}

#[tokio::test]
async fn a_two_episode_file_replaces_both_single_episode_files() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;

    // Each episode holds its own distinct 720p single-episode file.
    let old_a = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv"
    );
    let old_b = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E08 - Episode 8 WEBDL-720p.mkv"
    );
    seed_existing_file(&storage, &old_a, QualityTier::WebDl720p, &[ep7]).await;
    seed_existing_file(&storage, &old_b, QualityTier::WebDl720p, &[ep8]).await;
    write_video(Path::new(&old_a), "old E07");
    write_video(Path::new(&old_b), "old E08");

    // Incoming single 1080p file covering BOTH E07 and E08.
    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_video_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-multi-upg", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "hash-multi-upg", None, at(6_000))
        .await
        .expect("import");
    let [
        TvImportOutcome::Upgraded {
            file,
            previous_quality,
            ..
        },
    ] = outcomes.as_slice()
    else {
        panic!("the two-episode file replaces both episodes' files: {outcomes:?}");
    };

    assert_eq!(
        (
            Some(QualityTier::WebDl720p),
            (false, false),
            vec![file.path.clone()],
            vec![file.path.clone()],
            (
                vec![EpisodeHistoryKind::Upgraded],
                vec![EpisodeHistoryKind::Upgraded]
            ),
        ),
        (
            *previous_quality,
            (
                PathBuf::from(&old_a).exists(),
                PathBuf::from(&old_b).exists()
            ),
            sorted_paths(storage.episode_files().for_episode(ep7).await.expect("e7")),
            sorted_paths(storage.episode_files().for_episode(ep8).await.expect("e8")),
            (
                history_kinds(&storage, ep7).await,
                history_kinds(&storage, ep8).await
            ),
        ),
        "the two-episode file replaces each episode's own file, which is deleted",
    );
    storage.close().await;
}

// Newest first.
async fn history_kinds(storage: &Storage, episode_id: i64) -> Vec<EpisodeHistoryKind> {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history reads")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

#[tokio::test]
async fn a_pack_file_spanning_a_filed_and_a_file_less_episode_replaces_the_filed_ones_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    let old_e07 = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv"
    );
    seed_existing_file(&storage, &old_e07, QualityTier::WebDl720p, &[ep7]).await;
    write_video(Path::new(&old_e07), "old E07");

    let (_dl, content_path) = staged_video_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &["Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP.mkv"],
    );
    let client = FakeDownloadClient::completed("hash-pack-mixed", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack-mixed", None, at(6_000))
        .await
        .expect("import");

    assert_eq!(
        (
            true,
            false,
            vec![EpisodeHistoryKind::Upgraded],
            vec![EpisodeHistoryKind::Imported],
        ),
        (
            matches!(outcomes.as_slice(), [TvImportOutcome::Upgraded { .. }]),
            PathBuf::from(&old_e07).exists(),
            history_kinds(&storage, ep7).await,
            history_kinds(&storage, ep8).await,
        ),
        "the pack file replaces E07's file, so E07 reads upgraded and E08, which held no \
         file, imported: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_better_file_keeps_a_held_file_shared_beyond_its_episodes_for_the_other_episode() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8, 9]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    let ep9 = episode_id(&storage, seeded.series_id, 3, 9).await;

    // A multi-episode 720p file shared by E08 (covered) and E09 (NOT covered).
    let shared =
        format!("{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E08-E09 WEBDL-720p.mkv");
    seed_existing_file(&storage, &shared, QualityTier::WebDl720p, &[ep8, ep9]).await;
    write_video(Path::new(&shared), "shared");

    // Incoming 1080p covering E07 + E08, of the shared file's length; E08's
    // file is shared with E09, which the new file does not hold.
    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_video_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-shared", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "hash-shared", None, at(6_000))
        .await
        .expect("the better file lands");
    let [TvImportOutcome::Upgraded { file, .. }] = outcomes.as_slice() else {
        panic!("the better file replaces E08's shared file: {outcomes:?}");
    };
    assert_eq!(
        (
            true,
            vec![shared.clone()],
            vec![file.path.clone()],
            vec![file.path.clone()],
            vec![EpisodeHistoryKind::Upgraded],
            vec![EpisodeHistoryKind::Imported],
        ),
        (
            PathBuf::from(&shared).exists(),
            sorted_paths(storage.episode_files().for_episode(ep9).await.expect("e9")),
            sorted_paths(storage.episode_files().for_episode(ep8).await.expect("e8")),
            sorted_paths(storage.episode_files().for_episode(ep7).await.expect("e7")),
            history_kinds(&storage, ep8).await,
            history_kinds(&storage, ep7).await,
        ),
        "the shared file stays on disk and keeps E09; E07 and E08 have only the better file",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_two_episode_upgrade_replaces_every_held_file_within_its_episodes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    let double =
        format!("{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07-E08 WEBDL-720p.mkv");
    let single = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv"
    );
    seed_existing_file(&storage, &double, QualityTier::WebDl720p, &[ep7, ep8]).await;
    seed_existing_file(&storage, &single, QualityTier::WebDl720p, &[ep7]).await;
    write_video(Path::new(&double), "old E07-E08");
    write_video(Path::new(&single), "old E07");

    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_video_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-two-upg", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .measured_by(Some(common::lengths()));

    let outcomes = pipeline
        .on_download_complete(&client, "hash-two-upg", None, at(6_000))
        .await
        .expect("import");
    let [
        TvImportOutcome::Upgraded {
            file,
            previous_quality,
            ..
        },
    ] = outcomes.as_slice()
    else {
        panic!("the better file replaces the E07-E08 file and E07's own: {outcomes:?}");
    };
    assert_eq!(
        (
            Some(QualityTier::WebDl720p),
            (false, false),
            vec![file.path.clone()],
            vec![file.path.clone()],
        ),
        (
            *previous_quality,
            (
                PathBuf::from(&double).exists(),
                PathBuf::from(&single).exists()
            ),
            sorted_paths(storage.episode_files().for_episode(ep7).await.expect("e7")),
            sorted_paths(storage.episode_files().for_episode(ep8).await.expect("e8")),
        ),
        "the E07-E08 file and E07's own file are both replaced and deleted",
    );
    storage.close().await;
}

// A multi-episode incoming that is not an upgrade lands nothing: no existing
// file is deleted, no new file is attached, and the file's outcome says so.
#[tokio::test]
async fn multi_episode_non_upgrade_lands_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;

    // Each episode already holds a 1080p single-episode file.
    let old_a = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    let old_b = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv"
    );
    let id_a = seed_existing_file(&storage, &old_a, QualityTier::WebDl1080p, &[ep7]).await;
    let id_b = seed_existing_file(&storage, &old_b, QualityTier::WebDl1080p, &[ep8]).await;

    // Incoming 720p covering both — strictly worse, not an upgrade.
    let release = "Breaking.Bad.S03E07E08.720p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-noupg", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-noupg", None, at(6_000))
        .await
        .expect("a file that is no upgrade is a per-file outcome");
    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::NotAnUpgrade {
                reason: HeldFileKept::NotAnUpgrade {
                    candidate: QualityTier::WebDl720p,
                    existing: QualityTier::WebDl1080p,
                },
                ..
            }]
        ),
        "a worse multi-episode incoming lands nothing, saying why: {outcomes:?}",
    );

    assert!(PathBuf::from(&old_a).exists() && PathBuf::from(&old_b).exists());
    assert!(
        storage
            .episode_files()
            .by_id(id_a)
            .await
            .expect("a")
            .is_some()
    );
    assert!(
        storage
            .episode_files()
            .by_id(id_b)
            .await
            .expect("b")
            .is_some()
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len()
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep8)
            .await
            .expect("e8")
            .len()
    );
    storage.close().await;
}

// A season pack whose first file is no upgrade for its episode still lands the
// rest: the held file stays, the other episodes get theirs.
#[tokio::test]
async fn a_season_pack_lands_its_other_files_when_one_is_not_an_upgrade() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[6, 7, 8]).await;
    let ep6 = episode_id(&storage, seeded.series_id, 3, 6).await;
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    let ep8 = episode_id(&storage, seeded.series_id, 3, 8).await;
    let held = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E06 - Episode 6 Bluray-1080p.mkv"
    );
    seed_existing_file(&storage, &held, QualityTier::BluRay1080p, &[ep6]).await;

    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E06.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("a file that is no upgrade is a per-file outcome, not a whole-download error");

    let imported = outcomes
        .iter()
        .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
        .count();
    let kept: Vec<HeldFileKept> = outcomes
        .iter()
        .filter_map(|o| match o {
            TvImportOutcome::NotAnUpgrade { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(
        (
            3,
            2,
            vec![HeldFileKept::CutoffSatisfied {
                existing: QualityTier::BluRay1080p,
                cutoff: QualityTier::BluRay1080p,
            }],
        ),
        (outcomes.len(), imported, kept),
        "the two file-less episodes import and the held file, at the cutoff, stays: \
         {outcomes:?}",
    );
    assert_eq!(
        vec![held],
        recorded_paths(&storage, ep6).await,
        "the held file stays the episode's only file",
    );
    for episode in [ep7, ep8] {
        assert_eq!(
            1,
            storage
                .episode_files()
                .for_episode(episode)
                .await
                .expect("episode files")
                .len(),
            "a file-less episode of the pack lands its file",
        );
    }
    storage.close().await;
}

// A file sits at its final library destination (byte-identical to the incoming) but NO `episode_file` row backs it (a DB failure landed the file but not the row on a prior tick).
#[tokio::test]
async fn orphan_destination_with_no_db_row_is_adopted() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let ep = episode_id(&storage, seeded.series_id, 3, 7).await;

    // The episode starts `missing`: no file row backs it.
    assert!(
        storage
            .episode_files()
            .for_episode(ep)
            .await
            .expect("e7")
            .is_empty(),
        "episode starts with no file (missing)",
    );

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    // Place a byte-identical file at the FINAL destination, with no DB row (the
    // orphan): same bytes the source carries (`bytes of <filename>`).
    let dest = format!(
        "{root_path}/Breaking Bad/Season 03/Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv"
    );
    std::fs::create_dir_all(PathBuf::from(&dest).parent().expect("parent")).expect("mkdir dest");
    std::fs::write(&dest, format!("bytes of {release}.mkv")).expect("write orphan dest");

    let client = FakeDownloadClient::completed("hash-adopt", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-adopt", None, at(5_000))
        .await
        .expect("import");
    assert_eq!(1, outcomes.len());
    let TvImportOutcome::Imported { file, episode_ids } = &outcomes[0] else {
        panic!("expected Imported (adopted), got {:?}", outcomes[0]);
    };
    assert_eq!(
        dest, file.path,
        "the adopted file is the existing destination"
    );
    assert_eq!(vec![ep], *episode_ids);

    // The episode is no longer missing: exactly one file row, recorded at the
    // destination path, with an Imported history row.
    let files = storage.episode_files().for_episode(ep).await.expect("e7");
    assert_eq!(1, files.len(), "the orphan is now recorded and attached");
    assert_eq!(dest, files[0].path);
    assert_eq!(Some(QualityTier::WebDl1080p), files[0].quality);
    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.kind == EpisodeHistoryKind::Imported),
        "an Imported history row was written for the adoption: {history:?}",
    );
    storage.close().await;
}

// A file whose parsed SxxEyy resolves no episode row
// must not abort the whole download: the other files still import, the unmatched
// file surfaces as a per-file `NoEpisodeMatch` outcome, and the call returns Ok.

#[tokio::test]
async fn season_pack_imports_matched_files_when_one_has_no_episode_row() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // Only S03E07 exists in the library; S03E08 has no episode row.
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("a missing episode row is a per-file skip, not a whole-download error");

    let imported = outcomes
        .iter()
        .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
        .count();
    let no_episode = outcomes
        .iter()
        .filter(|o| matches!(o, TvImportOutcome::NoEpisodeMatch { .. }))
        .count();
    assert_eq!(
        (1, 1),
        (imported, no_episode),
        "one file imports, the row-less file is NoEpisodeMatch: {outcomes:?}",
    );

    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len(),
        "the matched S03E07 file imports despite the row-less sibling",
    );
    storage.close().await;
}

// The unmatched file's `NoEpisodeMatch` outcome carries the SxxEyy tag and the source path, so a future tick / the loop can identify it.
#[tokio::test]
async fn no_episode_row_outcome_carries_the_tag_and_source() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("import");
    let tag = outcomes
        .iter()
        .find_map(|o| match o {
            TvImportOutcome::NoEpisodeMatch { tag, .. } => Some(tag.clone()),
            _ => None,
        })
        .expect("a NoEpisodeMatch outcome is present");
    assert_eq!(
        "S03E08", tag,
        "the outcome tag names the unresolved season/episode",
    );
    storage.close().await;
}

// A multi-episode file is all-or-nothing: S03E12E13 where only S03E12 exists (S03E13 has no row) yields a single `NoEpisodeMatch` for the whole file — E12 is NOT imported.
#[tokio::test]
async fn multi_episode_file_with_one_missing_row_lands_nothing_for_that_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    // S03E07 and S03E12 exist; S03E13 does not.
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 12]).await;

    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E12E13.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("import returns Ok");
    let no_episode = outcomes
        .iter()
        .filter(|o| matches!(o, TvImportOutcome::NoEpisodeMatch { .. }))
        .count();
    assert_eq!(
        1, no_episode,
        "the multi-episode file is one NoEpisodeMatch outcome: {outcomes:?}",
    );

    // E12 landed nothing — the file was all-or-nothing on the missing E13.
    let ep12 = episode_id(&storage, seeded.series_id, 3, 12).await;
    assert!(
        storage
            .episode_files()
            .for_episode(ep12)
            .await
            .expect("e12")
            .is_empty(),
        "E12 imports nothing because the multi-episode file is all-or-nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn matched_file_imports_alongside_a_row_less_multi_episode_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 12]).await;

    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E12E13.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(&client, "hash-pack", None, at(5_000))
        .await
        .expect("import");

    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len(),
        "the matched S03E07 file imports despite the row-less multi-episode sibling",
    );
    storage.close().await;
}

// A genuine storage failure is still systemic: it must abort with Err, never be swallowed into a per-file outcome the way a missing episode row now is.
#[tokio::test]
async fn storage_failure_still_aborts_the_download() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-fail", release, content_path);
    let (bus, _disp) = common::quiet_bus();

    // Close the pool so every storage read the pipeline issues fails — a
    // systemic seam failure, not a per-file no-match.
    storage.close().await;
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let result = pipeline
        .on_download_complete(&client, "hash-fail", None, at(5_000))
        .await;
    assert!(
        matches!(result, Err(ImportError::Storage(_))),
        "a storage failure aborts the whole download: {result:?}",
    );
}

#[tokio::test]
async fn a_failing_plex_refresh_still_imports_the_episode() {
    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Tv)];

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-plex-500", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-plex-500", None, at(5_000))
        .await
        .expect("the import completes despite a failing plex refresh");

    assert_eq!(
        1,
        outcomes
            .iter()
            .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
            .count(),
        "the episode still imports: {outcomes:?}",
    );
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len(),
        "the imported file row is present",
    );
    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    assert_eq!(1, received.len(), "the refresh reached plex and failed");
    storage.close().await;
}

// A hung Plex `refresh` must not
// stall the per-file import beyond the refresh's own time bound. Driven through
// the `test-util` `with_refresh_timeout` seam: a wiremock Plex whose refresh
// stalls far longer than a near-zero `refresh_timeout`, asserting the import
// completes (the episode lands) and returns fast — the timeout bounded the
// otherwise-blocking refresh. Real-clock by necessity (the property is wall-time);
// the margin (a 2s stall vs a 50ms bound, asserted under 1s) is wide, following
// the cider-http error-test sub-second-delay precedent.
#[cfg(feature = "test-util")]
#[tokio::test]
async fn a_hung_plex_refresh_does_not_stall_the_import() {
    use std::time::Instant;

    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    const PLEX_STALL: Duration = Duration::from_secs(2);
    const REFRESH_TIMEOUT: Duration = Duration::from_millis(50);

    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;

    // A Plex that accepts the refresh but never answers within the bound.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(PLEX_STALL))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Tv)];

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-plex", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default())
        .with_refresh_timeout(REFRESH_TIMEOUT);

    let started = Instant::now();
    let outcomes = pipeline
        .on_download_complete(&client, "hash-plex", None, at(5_000))
        .await
        .expect("the import completes despite a hung plex refresh");
    let elapsed = started.elapsed();

    assert_eq!(
        1,
        outcomes
            .iter()
            .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
            .count(),
        "the episode still imports: {outcomes:?}",
    );
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("e7")
            .len(),
        "the imported file landed",
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "the refresh timeout bounded the import ({elapsed:?}); a hung plex would have taken {PLEX_STALL:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_import_refreshes_plex_and_jellyfin() {
    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("the library dir is created");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let plex = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plex)
        .await;
    let jellyfin = jellyfin_server(Duration::ZERO).await;
    let notifiers = [
        common::plex_notifier(&plex, MediaType::Tv),
        jellyfin_notifier(&jellyfin),
    ];

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-two-servers", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-two-servers", None, at(5_000))
        .await
        .expect("the import completes");

    assert_eq!(
        1,
        outcomes
            .iter()
            .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
            .count(),
        "the episode imports: {outcomes:?}",
    );
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("episode 7's files are read")
            .len(),
        "the imported file row is present",
    );
    assert_eq!(
        vec!["/library/sections/1/refresh"],
        received_paths(&plex).await,
        "Plex received one refresh of its series section",
    );
    assert_eq!(
        vec![
            "/Library/VirtualFolders".to_owned(),
            format!("/Items/{JELLYFIN_SHOWS_ID}/Refresh"),
        ],
        received_paths(&jellyfin).await,
        "Jellyfin received one refresh of its TV library",
    );
    storage.close().await;
}

// A hung Jellyfin beside a healthy Plex: the import lands and returns within
// the refresh bound, and Plex still receives its refresh. Real clock by
// necessity, since a paused one would skip ahead through the stall: a 10s stall
// vs a 1s bound, asserted under 2s. Plex's refresh must land inside the bound,
// so the bound is wide enough for a loaded host's round trip.
#[cfg(feature = "test-util")]
#[tokio::test]
async fn a_hung_jellyfin_refresh_does_not_stall_the_import() {
    use std::time::Instant;

    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    const JELLYFIN_STALL: Duration = Duration::from_secs(10);
    const REFRESH_TIMEOUT: Duration = Duration::from_secs(1);

    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("the library dir is created");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let plex = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plex)
        .await;
    let jellyfin = jellyfin_server(JELLYFIN_STALL).await;
    let notifiers = [
        common::plex_notifier(&plex, MediaType::Tv),
        jellyfin_notifier(&jellyfin),
    ];

    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-hung-jellyfin", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default())
        .with_refresh_timeout(REFRESH_TIMEOUT);

    let started = Instant::now();
    let outcomes = pipeline
        .on_download_complete(&client, "hash-hung-jellyfin", None, at(5_000))
        .await
        .expect("the import completes despite a hung jellyfin refresh");
    let elapsed = started.elapsed();

    assert_eq!(
        1,
        outcomes
            .iter()
            .filter(|o| matches!(o, TvImportOutcome::Imported { .. }))
            .count(),
        "the episode still imports: {outcomes:?}",
    );
    let ep7 = episode_id(&storage, seeded.series_id, 3, 7).await;
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep7)
            .await
            .expect("episode 7's files are read")
            .len(),
        "the imported file landed",
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "the refresh timeout bounded the import ({elapsed:?}); a hung jellyfin would have taken {JELLYFIN_STALL:?}",
    );
    assert_eq!(
        vec!["/library/sections/1/refresh"],
        received_paths(&plex).await,
        "Plex still received its refresh",
    );
    assert_eq!(
        vec!["/Library/VirtualFolders"],
        received_paths(&jellyfin).await,
        "Jellyfin was asked and hung on its listing",
    );
    storage.close().await;
}

async fn load_series(storage: &Storage, id: i64) -> Series {
    storage
        .series()
        .by_id(id)
        .await
        .expect("load series")
        .expect("series present")
}

fn place_episode_file(root: &std::path::Path, subdir: &str, name: &str) -> PathBuf {
    let path = root.join(subdir).join(name);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, format!("episode bytes {name}")).expect("write");
    path
}

fn folder_of(file: &Path) -> &Path {
    file.parent().expect("a placed file has a folder")
}

#[tokio::test]
async fn adopt_in_place_takes_a_season_its_file_lacks_from_its_season_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 2, &[5]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let numbered = place_episode_file(lib.path(), "Breaking Bad/Series 2", "05 - Title.mkv");
    let unnumbered = place_episode_file(lib.path(), "Breaking Bad", "05 - Title.mkv");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .adopt_in_place(
            &series,
            &lib.path().join("Breaking Bad"),
            &[numbered, unnumbered],
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert_eq!(
        (true, true),
        (
            matches!(outcomes.first(), Some(TvImportOutcome::Imported { .. })),
            matches!(
                outcomes.get(1),
                Some(TvImportOutcome::NoEpisodeInRelease { .. })
            ),
        ),
        "a file in a Series 2 folder records S02E05, and one naming no season records nothing: {outcomes:?}",
    );
    storage.close().await;
}

async fn series_grab(storage: &Storage, series_id: i64, handle: &str) -> i64 {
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
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("grab")
        .id
}

// Grab `grab_id` of `series_id`, which recorded no coverage: its monitored episodes take its files.
fn uncovered(series_id: i64, grab_id: i64) -> SeriesGrab {
    SeriesGrab {
        grab_id,
        series_id,
        covered_episode_ids: BTreeSet::new(),
    }
}

// `(grab_id, imported_at)` of every `episode_files` row, by id, read from the table itself rather than from the row the pipeline returned.
async fn episode_file_grab_links(storage: &Storage) -> Vec<(Option<i64>, i64)> {
    sqlx::query_as("SELECT grab_id, imported_at FROM episode_files ORDER BY id")
        .fetch_all(storage.pool().read())
        .await
        .expect("episode file grab links")
}

#[tokio::test]
async fn an_import_with_no_series_grab_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-1", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(&client, "hash-1", None, at(5_000))
        .await
        .expect("import");

    assert_eq!(
        vec![(None, 5_000)],
        episode_file_grab_links(&storage).await,
        "an import no grab produced stores its file row unlinked, stamped at the import",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grabbed_single_episode_download_links_its_file_to_the_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let grab_id = series_grab(&storage, seeded.series_id, "hash-1").await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-1", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-1",
            Some(&uncovered(seeded.series_id, grab_id)),
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![(Some(grab_id), 5_000)],
        episode_file_grab_links(&storage).await,
        "the imported file's row records the grab it landed from, stamped at the import",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grabbed_season_pack_links_every_file_to_the_pack_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let grab_id = series_grab(&storage, seeded.series_id, "hash-pack").await;
    let (_dl, content_path) = staged_download(
        "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
        &[
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv",
            "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv",
        ],
    );
    let client = FakeDownloadClient::completed("hash-pack", "Breaking Bad S03", content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-pack",
            Some(&uncovered(seeded.series_id, grab_id)),
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![(Some(grab_id), 5_000); 2],
        episode_file_grab_links(&storage).await,
        "both files of the pack record the pack's grab",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_typed_pack_of_bare_episode_files_lands_under_its_series() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let grab_id = series_grab(&storage, seeded.series_id, "hash-bare").await;
    let torrent = "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(torrent, &["S03E07.mkv", "S03E08.mkv"]);
    let client = FakeDownloadClient::completed("hash-bare", torrent, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-bare",
            Some(&uncovered(seeded.series_id, grab_id)),
            at(5_000),
        )
        .await
        .expect("import");

    let mut qualities = Vec::new();
    for number in [7, 8] {
        let episode = episode_id(&storage, seeded.series_id, 3, number).await;
        qualities.push(
            storage
                .episode_files()
                .for_episode(episode)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.quality)
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        vec![vec![Some(QualityTier::WebDl1080p)]; 2],
        qualities,
        "both bare files land under the grab's series, at the torrent's quality",
    );
    storage.close().await;
}

async fn bare_episode_quality(torrent: &str, file: &str) -> Option<QualityTier> {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let grab_id = series_grab(&storage, seeded.series_id, "hash-bare").await;
    let (_dl, content_path) = staged_video_download(torrent, &[file]);
    let client = FakeDownloadClient::completed("hash-bare", torrent, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-bare",
            Some(&uncovered(seeded.series_id, grab_id)),
            at(5_000),
        )
        .await
        .expect("import");

    let episode = episode_id(&storage, seeded.series_id, 3, 7).await;
    let files = storage
        .episode_files()
        .for_episode(episode)
        .await
        .expect("files");
    storage.close().await;
    assert_eq!(1, files.len(), "the bare file lands on S03E07");
    files.into_iter().next().and_then(|file| file.quality)
}

#[tokio::test]
async fn a_bare_episode_file_takes_the_tier_its_own_folder_names() {
    assert_eq!(
        Some(QualityTier::WebDl1080p),
        bare_episode_quality(
            "Breaking Bad S03",
            "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP/S03E07.mkv",
        )
        .await,
    );
}

#[tokio::test]
async fn a_bare_episode_file_below_a_season_folder_takes_its_downloads_tier() {
    assert_eq!(
        Some(QualityTier::WebDl1080p),
        bare_episode_quality(
            "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP",
            "Season 3/S03E07.mkv",
        )
        .await,
    );
}

#[tokio::test]
async fn a_grabbed_multi_episode_file_links_its_one_row_to_the_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7, 8]).await;
    let grab_id = series_grab(&storage, seeded.series_id, "hash-multi").await;
    let release = "Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GROUP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-multi", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-multi",
            Some(&uncovered(seeded.series_id, grab_id)),
            at(5_000),
        )
        .await
        .expect("import");
    let backed = match &outcomes[..] {
        [TvImportOutcome::Imported { episode_ids, .. }] => episode_ids.len(),
        _ => 0,
    };

    assert_eq!(
        (2, vec![(Some(grab_id), 5_000)]),
        (backed, episode_file_grab_links(&storage).await),
        "one file row backs both episodes and records the grab once",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grabbed_upgrade_links_the_replacing_file_to_the_upgrade_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 3, &[7]).await;
    let first = series_grab(&storage, seeded.series_id, "hash-720p").await;
    let upgrade = series_grab(&storage, seeded.series_id, "hash-1080p").await;
    let (bus, _disp) = common::quiet_bus();
    for (handle, release, grab_id, now) in [
        (
            "hash-720p",
            "Breaking.Bad.S03E07.720p.WEB-DL.x264-GROUP",
            first,
            5_000,
        ),
        (
            "hash-1080p",
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP",
            upgrade,
            6_000,
        ),
    ] {
        let (_dl, content_path) = staged_video_download(release, &[&format!("{release}.mkv")]);
        let client = FakeDownloadClient::completed(handle, release, content_path);
        TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
            .measured_by(Some(common::lengths()))
            .on_download_complete(
                &client,
                handle,
                Some(&uncovered(seeded.series_id, grab_id)),
                at(now),
            )
            .await
            .expect("import");
    }

    assert_eq!(
        vec![(Some(upgrade), 6_000)],
        episode_file_grab_links(&storage).await,
        "the 1080p upgrade leaves one row, linked to the grab that landed it",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert_eq!(
        vec![(None, 5_000)],
        episode_file_grab_links(&storage).await,
        "a scan-adopted episode file came from no grab, so its row stays unlinked",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_episode_file_at_its_own_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep = episode_id(&storage, seeded.series_id, 1, 1).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    assert_eq!(
        vec![on_disk.display().to_string()],
        files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "one episode_files row attached to the episode, at the file's own path",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_writes_imported_episode_history() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep = episode_id(&storage, seeded.series_id, 1, 1).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let history = storage
        .episode_history()
        .by_episode(ep)
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.kind == EpisodeHistoryKind::Imported),
        "an Imported history row was written for the adoption: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_records_the_tier_an_episode_name_states() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let named = place_episode_file(
        lib.path(),
        "Breaking Bad/Season 1",
        "Breaking Bad - S01E01 - Pilot WEBDL-1080p.mkv",
    );
    let unnamed = place_episode_file(
        lib.path(),
        "Breaking Bad/Season 1",
        "Breaking Bad - S01E02 - Second.mkv",
    );

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            &lib.path().join("Breaking Bad"),
            &[named, unnamed],
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let mut qualities = Vec::new();
    for number in [1, 2] {
        let ep = episode_id(&storage, seeded.series_id, 1, number).await;
        let files = storage
            .episode_files()
            .for_episode(ep)
            .await
            .expect("files");
        qualities.extend(files.into_iter().map(|file| file.quality));
    }
    assert_eq!(
        vec![Some(QualityTier::WebDl1080p), None],
        qualities,
        "an adopted episode file records the tier its name states, and none when it states none",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_episode_extra_records_no_tier_whatever_its_name_states() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep = episode_id(&storage, seeded.series_id, 1, 1).await;
    let extra = place_episode_file(
        lib.path(),
        "Breaking Bad/Featurettes",
        "Breaking Bad - S01E01 - Making of WEBDL-1080p.mkv",
    );

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            &lib.path().join("Breaking Bad"),
            std::slice::from_ref(&extra),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    assert_eq!(
        vec![None],
        files
            .into_iter()
            .map(|file| file.quality)
            .collect::<Vec<_>>(),
        "a Plex extra never stands for its episode's quality",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_does_not_mutate_the_filesystem() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");
    let before = scan_fixture::fingerprint_tree(&[lib.path()]);

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert_eq!(
        before,
        scan_fixture::fingerprint_tree(&[lib.path()]),
        "adoption moved / renamed / copied / hardlinked / touched nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_is_idempotent_on_the_leaf_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep = episode_id(&storage, seeded.series_id, 1, 1).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("first adopt");
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(6_000),
        )
        .await
        .expect("second adopt");

    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep)
            .await
            .expect("files")
            .len(),
        "the second adoption of the same path created no second row",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_reports_a_file_recorded_for_another_series_as_a_conflict() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let holder = seed_series(
        &storage,
        &format!("{root_path}/holder"),
        81189,
        "Breaking Bad",
        1,
        &[1],
    )
    .await;
    let adopter = seed_series(
        &storage,
        &format!("{root_path}/adopter"),
        273_181,
        "Better Call Saul",
        1,
        &[1],
    )
    .await;
    let holders_episode = episode_id(&storage, holder.series_id, 1, 1).await;
    let adopters_episode = episode_id(&storage, adopter.series_id, 1, 1).await;
    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &load_series(&storage, holder.series_id).await,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("the holder adopts the file");

    let outcomes = pipeline
        .adopt_in_place(
            &load_series(&storage, adopter.series_id).await,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(6_000),
        )
        .await
        .expect("the second adopt");

    let path = on_disk.display().to_string();
    assert_eq!(
        (
            vec![TvImportOutcome::Conflict {
                source: path.clone(),
                destination: path.clone(),
            }],
            Vec::<String>::new(),
            vec![path],
        ),
        (
            outcomes,
            recorded_paths(&storage, adopters_episode).await,
            recorded_paths(&storage, holders_episode).await,
        ),
        "the adopt never takes another series' file for its own",
    );
    storage.close().await;
}

// The scan does not fabricate a tier for TV.
#[tokio::test]
async fn adopted_episode_file_quality_is_null() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep = episode_id(&storage, seeded.series_id, 1, 1).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let files = storage
        .episode_files()
        .for_episode(ep)
        .await
        .expect("files");
    assert_eq!(None, files[0].quality, "adopted episode quality stays NULL");
    storage.close().await;
}

// Adopting S01E01 at t=5000 leaves it, its season and the episode airing at t=9000 monitored, and the episode that aired at t=1000 without a file and the undated one unmonitored.
#[tokio::test]
async fn adopt_in_place_monitors_the_episode_its_season_and_its_upcoming_episodes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let season_id = storage
        .seasons()
        .by_series(seeded.series_id)
        .await
        .expect("seasons")[0]
        .id;
    for (number, aired_at) in [(3, Some(at(9_000))), (4, None)] {
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: seeded.series_id,
                season_id,
                number,
                absolute_number: Some(number),
                title: Some(format!("Episode {number}")),
                aired_at,
                monitored: false,
            })
            .await
            .expect("episode");
    }
    // The pre-adopt state the scan creates: the season and its episodes
    // unmonitored, no file.
    set_season_monitored(&storage, seeded.series_id, 1, false).await;
    for number in [1, 2] {
        let ep = episode_id(&storage, seeded.series_id, 1, number).await;
        storage
            .episodes()
            .set_monitored(ep, false)
            .await
            .expect("unmonitor");
    }

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    let season_monitored = storage
        .seasons()
        .by_series(seeded.series_id)
        .await
        .expect("seasons")[0]
        .monitored;
    let episodes: BTreeMap<u16, bool> = storage
        .episodes()
        .by_series(seeded.series_id)
        .await
        .expect("episodes")
        .into_iter()
        .map(|episode| (episode.number, episode.monitored))
        .collect();
    assert_eq!(
        (
            true,
            BTreeMap::from([(1, true), (2, false), (3, true), (4, false)])
        ),
        (season_monitored, episodes),
        "the adopt monitored E01, its season and the upcoming E03; the aired E02 and the \
         undated E04 kept their flags",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_skips_a_file_with_no_episode_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;

    let on_disk = place_episode_file(lib.path(), "Some Folder", "Breaking Bad featurette.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_in_place(
            &series,
            folder_of(&on_disk),
            std::slice::from_ref(&on_disk),
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::NoEpisodeInRelease { .. }]
        ),
        "a file with no SxxEyy is one NoEpisodeInRelease outcome: {outcomes:?}",
    );
    storage.close().await;
}

// The bad file is listed first, so a whole-unit abort would leave the good file unadopted.
#[tokio::test]
async fn adopt_in_place_soft_skips_unmatched_episode_without_aborting_the_unit() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep1 = episode_id(&storage, seeded.series_id, 1, 1).await;

    // S01E09 has no seeded episode row; S01E01 does. Bad file first.
    let bad = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E09.mkv");
    let good = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E01.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_in_place(
            &series,
            &lib.path().join("Some Folder"),
            &[bad, good],
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, TvImportOutcome::NoEpisodeMatch { .. })),
        "the unmatched file surfaced as a soft NoEpisodeMatch: {outcomes:?}",
    );
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, TvImportOutcome::Imported { .. })),
        "the good file adopted despite the unmatched sibling listed first: {outcomes:?}",
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep1)
            .await
            .expect("files")
            .len(),
        "episode 1 was adopted — the bad file did not abort the unit",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_in_place_skips_a_non_utf8_path() {
    use std::os::unix::ffi::OsStrExt as _;
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let seeded = seed_series(&storage, &root_path, 81189, "Breaking Bad", 1, &[1, 2]).await;
    let series = load_series(&storage, seeded.series_id).await;
    let ep1 = episode_id(&storage, seeded.series_id, 1, 1).await;
    let ep2 = episode_id(&storage, seeded.series_id, 1, 2).await;

    // A non-UTF-8 name carrying an otherwise-valid S01E01 — rejected before parse.
    let bad = lib
        .path()
        .join("Some Folder")
        .join(std::ffi::OsStr::from_bytes(b"Breaking Bad S01E01 \xff.mkv"));
    std::fs::create_dir_all(bad.parent().expect("parent")).expect("mkdir");
    std::fs::write(&bad, b"bytes").expect("write");
    let good = place_episode_file(lib.path(), "Some Folder", "Breaking Bad S01E02.mkv");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_in_place(
            &series,
            &lib.path().join("Some Folder"),
            &[bad, good],
            at(5_000),
        )
        .await
        .expect("adopt in place");

    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, TvImportOutcome::SkippedNonUtf8Path { .. })),
        "the non-UTF-8 file surfaced as a soft skip: {outcomes:?}",
    );
    assert!(
        storage
            .episode_files()
            .for_episode(ep1)
            .await
            .expect("files")
            .is_empty(),
        "episode 1 got no row — its only file was the rejected non-UTF-8 one",
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(ep2)
            .await
            .expect("files")
            .len(),
        "the good sibling adopted despite the non-UTF-8 file",
    );
    storage.close().await;
}

async fn jellyfin_server(listing_delay: Duration) -> MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let server = MockServer::builder().start().await;
    let listing = serde_json::json!([
        {"Name": "Shows", "CollectionType": "tvshows", "ItemId": JELLYFIN_SHOWS_ID},
    ]);
    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(listing)
                .set_delay(listing_delay),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    server
}

fn jellyfin_notifier(server: &MockServer) -> Arc<dyn LibraryNotifier> {
    Arc::new(
        JellyfinClient::create(
            JellyfinConfig::new(
                BaseUrl::parse(&server.uri()).expect("the server URI parses"),
                SecretString::new("5f0c2a9e8b7d4c3e9a1f6b2d8e4c7a90"),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("the jellyfin client builds"),
    )
}

async fn received_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

// TMDB's titles of Great Greek Myths seasons 1 and 2, the series whose ROKU and
// MVGroup releases number episodes in another order.
const GREAT_GREEK_MYTHS: [(u16, &[&str]); 2] = [
    (
        1,
        &[
            "Zeus and the Conquest of Power",
            "Zeus in Love",
            "Prometheus, The Rebel of Olympus",
            "Hades, A Reluctant King",
            "Athena, Armed Wisdom",
            "Apollo, Shadow and Light",
            "Aphrodite, Dictated by Desire",
            "Dionysus, An Outsider in the City",
            "Hermes, The Impenetrable Messenger",
            "Tartarus, The Damned of the Earth",
            "Psyche, Beauty and the Beast",
            "Perseus, The Look of Death",
            "Orpheus, A Hymn of Impossible Love",
            "Medea, Murderous Love",
            "Bellerophon, The Man Who Wanted to be a God",
            "Theseus, The Ravages of Oversight",
            "Dedalus and Icarus, A Shattered Dream",
            "Heracles, The Man Who Became a God",
            "Oedipus, The Riddle Solver",
            "Antigone, The Woman Who Said No",
        ],
    ),
    (
        2,
        &[
            "The Apple of Discord",
            "Time for Sacrifice",
            "The Wrath of Achilles",
            "The Blood of the Goddess",
            "Hector at the Gates",
            "The Fall of Patroclus",
            "The Shield of Hephaestus",
            "Priam Begs for His Son",
            "The Wooden Horse",
            "Troy in Flames",
        ],
    ),
];

const HADES_RELEASE: &str =
    "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264";

// Great Greek Myths (2015) with its two seasons titled as TMDB titles them,
// every episode monitored.
async fn seed_great_greek_myths(storage: &Storage, root_path: &str) -> i64 {
    let series_id = seed_series(storage, root_path, 318_970, "Great Greek Myths", 1, &[])
        .await
        .series_id;
    sqlx::query("UPDATE series SET year = 2015 WHERE id = ?1")
        .bind(series_id)
        .execute(storage.pool().write())
        .await
        .expect("first-air year");
    let first = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")
        .into_iter()
        .next()
        .expect("season 1")
        .id;
    for (season, titles) in GREAT_GREEK_MYTHS {
        let season_id = if season == 1 {
            first
        } else {
            storage
                .seasons()
                .create(&NewSeason {
                    series_id,
                    number: season,
                    monitored: true,
                })
                .await
                .expect("season")
                .id
        };
        for (number, title) in (1..).zip(titles) {
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id,
                    season_id,
                    number,
                    absolute_number: None,
                    title: Some((*title).to_owned()),
                    aired_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("episode");
        }
    }
    series_id
}

#[tokio::test]
async fn a_file_lands_on_the_episode_its_title_names_under_that_episodes_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    let (_dl, content_path) = staged_download(HADES_RELEASE, &[&format!("{HADES_RELEASE}.mkv")]);
    let client = FakeDownloadClient::completed("hash-hades", HADES_RELEASE, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-hades", None, at(5_000))
        .await
        .expect("import");

    let hades = episode_id(&storage, series_id, 1, 4).await;
    let prometheus = episode_id(&storage, series_id, 1, 3).await;
    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[hades]),
        "the S01E03 Hades release lands on cider's E04 Hades: {outcomes:?}",
    );
    assert_eq!(
        vec![format!(
            "{root_path}/Great Greek Myths/Season 01/Great Greek Myths - S01E04 - Hades, A Reluctant King WEBDL-1080p.mkv"
        )],
        recorded_paths(&storage, hades).await,
        "named as cider names E04",
    );
    assert!(
        recorded_paths(&storage, prometheus).await.is_empty(),
        "the numbered E03 takes no file",
    );
    let history: Vec<EpisodeHistory> = storage
        .episode_history()
        .by_episode(hades)
        .await
        .expect("history");
    assert!(
        history
            .iter()
            .any(|row| row.kind == EpisodeHistoryKind::Imported),
        "E04 records the import: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_season_two_release_titled_as_a_season_one_episode_lands_there() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    let release =
        "Great.Greek.Myths.S02E01.Psyche.Beauty.and.the.Beast.1080p.WEB.x264.AC3.MVGroup.org";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-psyche", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-psyche", None, at(5_000))
        .await
        .expect("import");

    let psyche = episode_id(&storage, series_id, 1, 11).await;
    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[psyche]),
        "MVGroup's S02E01 Psyche lands on S01E11: {outcomes:?}",
    );
    assert!(
        recorded_paths(&storage, episode_id(&storage, series_id, 2, 1).await)
            .await
            .is_empty(),
        "S02E01 takes no file",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_file_reading_no_title_takes_its_download_names_title() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    let (_dl, content_path) = staged_download(
        HADES_RELEASE,
        &["Great.Greek.Myths.S01E03.1080p.WEB-DL.mkv"],
    );
    let client = FakeDownloadClient::completed("hash-untitled", HADES_RELEASE, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-untitled", None, at(5_000))
        .await
        .expect("import");

    let hades = episode_id(&storage, series_id, 1, 4).await;
    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[hades]),
        "the untitled S01E03 file of the Hades download lands on E04: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_unmonitored_episode_its_grab_covers_takes_the_file_its_title_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    let hades = episode_id(&storage, series_id, 1, 4).await;
    for (season, _titles) in GREAT_GREEK_MYTHS {
        set_season_monitored(&storage, series_id, season, false).await;
    }
    for episode in storage
        .episodes()
        .by_series(series_id)
        .await
        .expect("episodes")
    {
        storage
            .episodes()
            .set_monitored(episode.id, false)
            .await
            .expect("unmonitor");
    }
    let (_dl, content_path) = staged_download(HADES_RELEASE, &[&format!("{HADES_RELEASE}.mkv")]);
    let client = FakeDownloadClient::completed("hash-covered", HADES_RELEASE, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let grab = SeriesGrab {
        grab_id: series_grab(&storage, series_id, "hash-covered").await,
        series_id,
        covered_episode_ids: BTreeSet::from([hades]),
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-covered", Some(&grab), at(5_000))
        .await
        .expect("import");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[hades]),
        "the covered, unmonitored E04 takes the Hades file: {outcomes:?}",
    );
    storage.close().await;
}

// MVGroup names Great Greek Myths' second season by its own title and year.
const ILIAD_RELEASE: &str =
    "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";

async fn give_the_iliad_alias(storage: &Storage, series_id: i64) {
    let write = storage
        .series()
        .set_aliases(
            series_id,
            &[SeriesAlias::new("Great Greek Myths The Iliad", Some(2019)).expect("alias")],
        )
        .await
        .expect("set the alias");
    assert!(
        matches!(write, AliasWrite::Saved { .. }),
        "the alias is stored: {write:?}",
    );
}

#[tokio::test]
async fn a_download_only_its_alias_names_lands_once_the_alias_is_set() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    let (_dl, content_path) = staged_download(ILIAD_RELEASE, &[&format!("{ILIAD_RELEASE}.mkv")]);
    let client = FakeDownloadClient::completed("hash-iliad", ILIAD_RELEASE, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let before = pipeline
        .on_download_complete(&client, "hash-iliad", None, at(5_000))
        .await
        .expect("import");
    give_the_iliad_alias(&storage, series_id).await;
    let after = pipeline
        .on_download_complete(&client, "hash-iliad", None, at(6_000))
        .await
        .expect("import");

    let apple = episode_id(&storage, series_id, 2, 1).await;
    assert!(
        matches!(before.as_slice(), [TvImportOutcome::NoSeriesMatch { .. }]),
        "without the alias the Iliad download names no series: {before:?}",
    );
    assert!(
        matches!(after.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[apple]),
        "with it the file lands on S02E01 The Apple of Discord: {after:?}",
    );
    assert_eq!(
        vec![format!(
            "{root_path}/Great Greek Myths/Season 02/Great Greek Myths - S02E01 - The Apple of Discord WEBDL-1080p.mkv"
        )],
        recorded_paths(&storage, apple).await,
        "named under the series' own title",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_claimed_download_its_alias_names_lands_on_the_episode_its_title_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    give_the_iliad_alias(&storage, series_id).await;
    let apple = episode_id(&storage, series_id, 2, 1).await;
    let (_dl, content_path) = staged_download(ILIAD_RELEASE, &[&format!("{ILIAD_RELEASE}.mkv")]);
    let client = FakeDownloadClient::completed("hash-iliad-grab", ILIAD_RELEASE, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let grab = SeriesGrab {
        grab_id: series_grab(&storage, series_id, "hash-iliad-grab").await,
        series_id,
        covered_episode_ids: BTreeSet::from([apple]),
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-iliad-grab", Some(&grab), at(5_000))
        .await
        .expect("import");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { episode_ids, .. }] if episode_ids == &[apple]),
        "the grabbed Iliad file lands on S02E01: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_alias_named_download_of_a_year_off_by_more_than_one_names_no_series() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    give_the_iliad_alias(&storage, series_id).await;
    let release = "Great.Greek.Myths.The.Iliad.2022.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-iliad-2022", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-iliad-2022", None, at(5_000))
        .await
        .expect("import");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::NoSeriesMatch { .. }]),
        "2022 is three years off the alias's 2019, so the release is another show: {outcomes:?}",
    );
    storage.close().await;
}

// An accepted residual: a release an alias names that numbers a season the
// series' own title already filled reads as that season's episode, by number.
#[tokio::test]
async fn an_untitled_alias_named_season_one_file_is_judged_against_the_series_season_one() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let series_id = seed_great_greek_myths(&storage, &root_path).await;
    give_the_iliad_alias(&storage, series_id).await;
    let zeus = episode_id(&storage, series_id, 1, 1).await;
    let held = format!(
        "{root_path}/Great Greek Myths/Season 01/Great Greek Myths - S01E01 - Zeus and the Conquest of Power WEBDL-1080p.mkv"
    );
    let held_id = seed_existing_file(&storage, &held, QualityTier::WebDl1080p, &[zeus]).await;
    let release = "Great.Greek.Myths.The.Iliad.2019.S01E01.720p.WEB-DL.x264-GRP";
    let (_dl, content_path) = staged_download(release, &[&format!("{release}.mkv")]);
    let client = FakeDownloadClient::completed("hash-iliad-s01", release, content_path);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(&client, "hash-iliad-s01", None, at(5_000))
        .await
        .expect("import");

    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::NotAnUpgrade {
                reason: HeldFileKept::NotAnUpgrade {
                    candidate: QualityTier::WebDl720p,
                    existing: QualityTier::WebDl1080p,
                },
                ..
            }]
        ),
        "the untitled S01E01 is judged against Zeus's held file and lands nothing: {outcomes:?}",
    );
    assert_eq!(
        vec![held_id],
        storage
            .episode_files()
            .for_episode(zeus)
            .await
            .expect("S01E01 files")
            .iter()
            .map(|file| file.id)
            .collect::<Vec<_>>(),
        "S01E01 keeps its one file",
    );
    storage.close().await;
}

const HELD: &str = "held";
const PICKED: &str = "picked";
// A download's episode, its largest file, and what comes with it.
const EPISODE: &str = "the whole episode";
const EXTRA: &str = "extra";
const BY_HAND: GrabbedBy = GrabbedBy::Operator { episode_id: None };
// The name a WEB-DL 1080p file of episodes 7 and 8 lands under.
const DOUBLE: &str = "Breaking Bad - S03E07-E08 WEBDL-1080p.mkv";
const EPISODE_8: &str = "Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv";
const PACK_OF_TWO: [&str; 2] = [
    "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP",
    "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GRP",
];

// Season 3 of *Breaking Bad* under the seeded profile (Blu-ray 1080p, its
// cutoff, before WEB-DL 1080p before WEB-DL 720p; no 2160p), every episode
// monitored, in a library of its own.
struct HeldSeason {
    storage: Storage,
    series_id: i64,
    adoptions: AdoptionLock,
    library: TempDir,
    _db: TempDir,
}

impl HeldSeason {
    async fn seed(episodes: &[u16]) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let library = TempDir::new().expect("library dir");
        let seeded = seed_series(
            &storage,
            &library.path().to_string_lossy(),
            81189,
            "Breaking Bad",
            3,
            episodes,
        )
        .await;
        Self {
            storage,
            series_id: seeded.series_id,
            adoptions: AdoptionLock::default(),
            library,
            _db: dir,
        }
    }

    fn folder(&self) -> PathBuf {
        self.library.path().join("Breaking Bad/Season 03")
    }

    async fn episode(&self, number: u16) -> i64 {
        episode_id(&self.storage, self.series_id, 3, number).await
    }

    async fn episodes(&self, numbers: &[u16]) -> Vec<i64> {
        let mut ids = Vec::new();
        for number in numbers {
            ids.push(self.episode(*number).await);
        }
        ids
    }

    async fn hold(&self, name: &str, tier: QualityTier, numbers: &[u16]) {
        let path = self.folder().join(name);
        let episodes = self.episodes(numbers).await;
        seed_existing_file(&self.storage, &path.to_string_lossy(), tier, &episodes).await;
        write_video(&path, HELD);
    }

    async fn import(
        &self,
        release: &str,
        files: &[&str],
        by: GrabbedBy,
        covered: &[u16],
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        let grab_id = self.grab(release, by).await;
        let files: Vec<(&str, &str)> = files.iter().map(|file| (*file, PICKED)).collect();
        self.import_grab(grab_id, release, &files, covered).await
    }

    async fn pick_for(&self, number: u16) -> GrabbedBy {
        GrabbedBy::Operator {
            episode_id: Some(self.episode(number).await),
        }
    }

    // A grab for the series, made after every file `hold` records.
    async fn grab(&self, release: &str, by: GrabbedBy) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: self.series_id,
                }),
                by,
                ..cider_storage::test_util::new_grab("rid", release, 1_000)
            })
            .await
            .expect("the grab")
            .id
    }

    async fn import_grab(
        &self,
        grab_id: i64,
        release: &str,
        files: &[(&str, &str)],
        covered: &[u16],
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        let grab = SeriesGrab {
            grab_id,
            series_id: self.series_id,
            covered_episode_ids: self.episodes(covered).await.into_iter().collect(),
        };
        let (bus, _disp) = common::quiet_bus();
        self.import_files(&bus, Some(&grab), release, files).await
    }

    async fn import_files(
        &self,
        bus: &EventBus,
        grab: Option<&SeriesGrab>,
        release: &str,
        files: &[(&str, &str)],
    ) -> Result<Vec<TvImportOutcome>, ImportError> {
        let download = TempDir::new().expect("download dir");
        for (file, tag) in files {
            write_video(&download.path().join(format!("{file}.mkv")), tag);
        }
        let client = FakeDownloadClient::completed("bb", release, download.path().to_path_buf());
        TvImportPipeline::new(&self.storage, bus, &[], self.adoptions.clone())
            .measured_by(Some(common::lengths()))
            .on_download_complete(&client, "bb", grab, at(5_000))
            .await
    }

    // The import of a WEB-DL 1080p file of episodes 7 and 8 behind the
    // operator's pick of the release numbered `numbers`, covering episode 7.
    async fn import_double_picked_as(&self, numbers: &str) {
        self.import(
            &format!("Breaking.Bad.{numbers}.1080p.WEB-DL.x264-GRP"),
            &["Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GRP"],
            BY_HAND,
            &[7],
        )
        .await
        .expect("the download is judged");
    }

    // Every file below the season's folder, a staged copy included, with the
    // episodes its row backs (none for an unrecorded file) and whose bytes it
    // holds.
    async fn files(&self) -> Vec<(String, Vec<u16>, &'static str)> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(self.folder()).expect("the season's folder lists") {
            let path = entry.expect("an entry").path();
            let row = self
                .storage
                .episode_files()
                .by_path(&path.to_string_lossy())
                .await
                .expect("the file's row reads");
            let mut backed = Vec::new();
            if let Some(row) = row {
                for id in self
                    .storage
                    .episode_files()
                    .episode_ids(row.id)
                    .await
                    .expect("the row's episodes")
                {
                    backed.push(
                        self.storage
                            .episodes()
                            .by_id(id)
                            .await
                            .expect("the episode reads")
                            .expect("the episode")
                            .number,
                    );
                }
            }
            backed.sort_unstable();
            let bytes = std::fs::read(&path).expect("the file reads");
            let tag = [HELD, PICKED, EPISODE, EXTRA]
                .into_iter()
                .find(|tag| bytes.ends_with(tag.as_bytes()))
                .unwrap_or("another");
            let name = path.file_name().expect("a name").to_string_lossy();
            found.push((name.into_owned(), backed, tag));
        }
        found.sort();
        found
    }

    async fn history(&self, number: u16) -> Vec<EpisodeHistoryKind> {
        history_kinds(&self.storage, self.episode(number).await).await
    }
}

fn file(name: &str, backed: &[u16], tag: &'static str) -> (String, Vec<u16>, &'static str) {
    (name.to_owned(), backed.to_vec(), tag)
}

#[tokio::test]
async fn a_picked_episode_of_the_same_quality_takes_the_held_files_name() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    let outcomes = season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("the pick lands");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { file, .. }]
            if file.size_bytes == std::fs::metadata(&file.path).expect("the landed file").len()
                && file.grab_id.is_some()),
        "the pick is imported, linked to its grab at its own size: {outcomes:?}",
    );
    assert_eq!(
        (
            vec![file(name, &[7], PICKED)],
            vec![EpisodeHistoryKind::Imported]
        ),
        (season.files().await, season.history(7).await),
        "the picked copy lies at the held file's name, with no staged copy left",
    );
}

#[tokio::test]
async fn a_picked_episode_waits_for_a_running_settle_before_it_replaces_anything() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let settling = season.adoptions.turn().await;
    let files = [release];
    let mut import = std::pin::pin!(season.import(release, &files, BY_HAND, &[7]));

    let finished = common::finishes_unheld(import.as_mut()).await;
    let meanwhile = season.files().await;
    drop(settling);
    import.await.expect("the pick lands");

    assert_eq!(
        (
            false,
            vec![file(name, &[7], HELD)],
            vec![file(name, &[7], PICKED)],
        ),
        (finished, meanwhile, season.files().await),
        "nothing is staged, recorded or replaced while a settle holds the turn",
    );
}

#[tokio::test]
async fn an_automatic_episode_of_the_same_quality_is_refused_and_recorded_nowhere() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let grab = SeriesGrab {
        grab_id: season.grab(release, GrabbedBy::Cider).await,
        series_id: season.series_id,
        covered_episode_ids: BTreeSet::from([season.episode(7).await]),
    };
    let capture = conflicts::capture().await;

    let outcomes = season
        .import_files(&capture.bus, Some(&grab), release, &[(release, PICKED)])
        .await
        .expect("a refusal is an outcome");
    capture
        .bus
        .publish(Event::EpisodeImportConflict(EpisodeImportConflict {
            series_id: season.series_id,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes: vec![7],
            source_path: conflicts::SENTINEL.to_owned(),
            destination_path: conflicts::SENTINEL.to_owned(),
        }))
        .expect("publish the sentinel");

    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::NotAnUpgrade {
                reason: HeldFileKept::NotAnUpgrade {
                    candidate: QualityTier::WebDl1080p,
                    existing: QualityTier::WebDl1080p,
                },
                ..
            }]
        ),
        "a copy no better than the held file is refused under that file's name too: {outcomes:?}",
    );
    assert_eq!(
        (
            vec![file(name, &[7], HELD)],
            Vec::<EpisodeHistoryKind>::new(),
            vec![conflicts::SENTINEL.to_owned()],
        ),
        (
            season.files().await,
            season.history(7).await,
            conflicts::destinations(&capture.server).await,
        ),
        "the held file stays, with no history row and no conflict event",
    );
}

#[tokio::test]
async fn an_episode_of_the_quality_held_at_the_cutoff_is_refused_for_the_cutoff() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv";
    season.hold(name, QualityTier::BluRay1080p, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.BluRay.x264-GRP";

    let outcomes = season
        .import(release, &[release], GrabbedBy::Cider, &[7])
        .await
        .expect("a refusal is an outcome");

    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::NotAnUpgrade {
                reason: HeldFileKept::CutoffSatisfied {
                    existing: QualityTier::BluRay1080p,
                    cutoff: QualityTier::BluRay1080p,
                },
                ..
            }]
        ),
        "the held file meets the cutoff: {outcomes:?}",
    );
    assert_eq!(
        (vec![file(name, &[7], HELD)], Vec::new()),
        (season.files().await, season.history(7).await),
        "the held file stays, with no history row",
    );
}

#[tokio::test]
async fn an_episode_download_with_no_grab_under_the_held_file_s_name_is_a_conflict_recorded_once() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let (bus, _disp) = common::quiet_bus();

    for poll in ["first", "second"] {
        let outcomes = season
            .import_files(&bus, None, release, &[(release, PICKED)])
            .await
            .expect("a conflict is an outcome");
        assert!(
            matches!(outcomes.as_slice(), [TvImportOutcome::Conflict { .. }]),
            "no grab is there to end on the {poll} poll: {outcomes:?}",
        );
    }

    assert_eq!(
        (
            vec![file(name, &[7], HELD)],
            vec![EpisodeHistoryKind::Failed]
        ),
        (season.files().await, season.history(7).await),
        "one history line tells of the download, and the held file stays",
    );
}

#[tokio::test]
async fn a_refused_episode_whose_name_no_file_of_its_own_holds_is_a_conflict() {
    let better = "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv";
    let taken = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    // The episodes whose file holds the name; none for a file no row records.
    for holders in [Vec::new(), vec![8]] {
        let season = HeldSeason::seed(&[7, 8]).await;
        season.hold(better, QualityTier::BluRay1080p, &[7]).await;
        if holders.is_empty() {
            write_video(&season.folder().join(taken), HELD);
        } else {
            season.hold(taken, QualityTier::WebDl1080p, &holders).await;
        }
        let grab_id = season.grab(release, GrabbedBy::Cider).await;

        for poll in ["first", "second"] {
            let outcomes = season
                .import_grab(grab_id, release, &[(release, PICKED)], &[7])
                .await
                .expect("a conflict is an outcome");
            assert!(
                matches!(outcomes.as_slice(), [TvImportOutcome::Conflict { .. }]),
                "a name held for {holders:?} is told of on the {poll} poll: {outcomes:?}",
            );
        }

        assert_eq!(
            (
                vec![file(better, &[7], HELD), file(taken, &holders, HELD)],
                vec![EpisodeHistoryKind::Failed],
                Vec::new(),
            ),
            (
                season.files().await,
                season.history(7).await,
                season.history(8).await,
            ),
            "neither file is touched and the conflict is recorded once: {holders:?}",
        );
    }
}

#[tokio::test]
async fn a_picked_episode_ranked_lower_replaces_the_held_file_and_reads_imported() {
    let season = HeldSeason::seed(&[7]).await;
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            &[7],
        )
        .await;
    let release = "Breaking.Bad.S03E07.720p.WEB-DL.x264-GRP";

    let outcomes = season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("the pick lands");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { .. }]),
        "a copy the profile ranks lower never reads as an upgrade: {outcomes:?}",
    );
    assert_eq!(
        (
            vec![file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv",
                &[7],
                PICKED
            )],
            vec![EpisodeHistoryKind::Imported],
        ),
        (season.files().await, season.history(7).await),
        "the pick replaces the episode's file at the cutoff",
    );
}

#[tokio::test]
async fn a_picked_better_episode_reads_upgraded() {
    let season = HeldSeason::seed(&[7]).await;
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv",
            QualityTier::WebDl720p,
            &[7],
        )
        .await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    let outcomes = season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("the pick lands");

    assert!(
        matches!(
            outcomes.as_slice(),
            [TvImportOutcome::Upgraded {
                previous_quality: Some(QualityTier::WebDl720p),
                ..
            }]
        ),
        "a pick cider would have taken itself is an upgrade: {outcomes:?}",
    );
    assert_eq!(
        vec![EpisodeHistoryKind::Upgraded],
        season.history(7).await,
        "and its history reads so",
    );
}

#[tokio::test]
async fn a_picked_pack_fills_the_missing_episodes_and_leaves_one_held_in_better_quality() {
    let season = HeldSeason::seed(&[5, 6, 7, 8, 9]).await;
    let better = "Breaking Bad - S03E05 - Episode 5 Bluray-1080p.mkv";
    let equal = "Breaking Bad - S03E06 - Episode 6 WEBDL-1080p.mkv";
    season.hold(better, QualityTier::BluRay1080p, &[5]).await;
    season.hold(equal, QualityTier::WebDl1080p, &[6]).await;
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv",
            QualityTier::WebDl720p,
            &[7],
        )
        .await;
    // The profile does not list 2160p, so the gate lands a listed copy beside it.
    let unlisted = "Breaking Bad - S03E08 - Episode 8 WEBDL-2160p.mkv";
    season.hold(unlisted, QualityTier::WebDl2160p, &[8]).await;

    let outcomes = season
        .import(
            "Breaking.Bad.S03.1080p.WEB-DL.x264-GRP",
            &[
                "Breaking.Bad.S03E05.1080p.WEB-DL.x264-GRP",
                "Breaking.Bad.S03E06.1080p.WEB-DL.x264-GRP",
                "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP",
                "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GRP",
                "Breaking.Bad.S03E09.1080p.WEB-DL.x264-GRP",
            ],
            BY_HAND,
            &[5, 6, 7, 8, 9],
        )
        .await
        .expect("the pack lands");

    assert!(
        matches!(
            outcomes.as_slice(),
            [
                TvImportOutcome::NotAnUpgrade {
                    reason: HeldFileKept::CutoffSatisfied {
                        existing: QualityTier::BluRay1080p,
                        cutoff: QualityTier::BluRay1080p,
                    },
                    ..
                },
                TvImportOutcome::Imported { .. },
                TvImportOutcome::Upgraded { .. },
                TvImportOutcome::Imported { .. },
                TvImportOutcome::Imported { .. },
            ]
        ),
        "the better file keeps its episode and every other episode takes the pack's: \
         {outcomes:?}",
    );
    assert_eq!(
        vec![
            file(better, &[5], HELD),
            file(equal, &[6], PICKED),
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                PICKED
            ),
            file(
                "Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv",
                &[8],
                PICKED
            ),
            file(unlisted, &[8], HELD),
            file(
                "Breaking Bad - S03E09 - Episode 9 WEBDL-1080p.mkv",
                &[9],
                PICKED
            ),
        ],
        season.files().await,
        "equal and worse files are replaced, better ones stay, the missing episode is filled",
    );
}

#[tokio::test]
async fn a_picked_pack_of_a_quality_the_profile_does_not_list_replaces_what_the_ladder_puts_below()
{
    let season = HeldSeason::seed(&[7, 8]).await;
    let listed = "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv";
    let unlisted = "Breaking Bad - S03E08 - Episode 8 WEBDL-2160p.mkv";
    season.hold(listed, QualityTier::WebDl720p, &[7]).await;
    season.hold(unlisted, QualityTier::WebDl2160p, &[8]).await;

    season
        .import(
            "Breaking.Bad.S03.2160p.WEB-DL.x265-GRP",
            &[
                "Breaking.Bad.S03E07.2160p.WEB-DL.x265-GRP",
                "Breaking.Bad.S03E08.2160p.WEB-DL.x265-GRP",
            ],
            BY_HAND,
            &[7, 8],
        )
        .await
        .expect("the pack lands");

    assert_eq!(
        vec![
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-2160p.mkv",
                &[7],
                PICKED
            ),
            file(unlisted, &[8], PICKED),
        ],
        season.files().await,
        "a 720p file and one as good are no better than the pack's 2160p",
    );
}

#[tokio::test]
async fn a_picked_pack_s_double_file_fills_the_missing_episode_beside_a_better_one() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let better = "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv";
    season.hold(better, QualityTier::BluRay1080p, &[7]).await;

    season
        .import(
            "Breaking.Bad.S03.1080p.WEB-DL.x264-GRP",
            &["Breaking.Bad.S03E07E08.1080p.WEB-DL.x264-GRP"],
            BY_HAND,
            &[7, 8],
        )
        .await
        .expect("the pack lands");

    assert_eq!(
        vec![
            file(better, &[7], HELD),
            file("Breaking Bad - S03E07-E08 WEBDL-1080p.mkv", &[7, 8], PICKED),
        ],
        season.files().await,
        "the episode that held none is filled and the better file stays",
    );
}

#[tokio::test]
async fn a_picked_episode_only_unlinks_a_file_that_backs_another_episode() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let shared = "Breaking Bad - S03E07-E08 Bluray-1080p.mkv";
    season.hold(shared, QualityTier::BluRay1080p, &[7, 8]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("the pick lands");

    assert_eq!(
        vec![
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                PICKED
            ),
            file(shared, &[8], HELD),
        ],
        season.files().await,
        "the shared file stays on disk for the episode the pick does not hold",
    );
}

#[tokio::test]
async fn a_picked_episode_never_takes_the_name_of_a_file_that_backs_another_episode() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let shared = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(shared, QualityTier::WebDl1080p, &[7, 8]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    let outcomes = season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("a conflict is an outcome");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Conflict { .. }]),
        "a file another episode still needs keeps its name: {outcomes:?}",
    );
    assert_eq!(
        vec![file(shared, &[7, 8], HELD)],
        season.files().await,
        "the shared file keeps its name and both its episodes",
    );
}

#[tokio::test]
async fn a_picked_episode_never_touches_a_file_in_an_extras_folder() {
    let season = HeldSeason::seed(&[6, 7]).await;
    let sibling = "Breaking Bad - S03E06 - Episode 6 WEBDL-720p.mkv";
    season.hold(sibling, QualityTier::WebDl720p, &[6]).await;
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv",
            QualityTier::WebDl720p,
            &[7],
        )
        .await;
    let extra = season.library.path().join("Breaking Bad/Extras/S03E07.mkv");
    seed_existing_file(
        &season.storage,
        &extra.to_string_lossy(),
        QualityTier::WebDl720p,
        &season.episodes(&[7]).await,
    )
    .await;
    let release = "Breaking.Bad.S03E07.720p.WEB-DL.x264-GRP";

    season
        .import(release, &[release], BY_HAND, &[7])
        .await
        .expect("the pick lands");

    assert_eq!(
        (
            vec![
                file(sibling, &[6], HELD),
                file(
                    "Breaking Bad - S03E07 - Episode 7 WEBDL-720p.mkv",
                    &[7],
                    PICKED
                ),
            ],
            true,
            2,
        ),
        (
            season.files().await,
            extra.exists(),
            recorded_paths(&season.storage, season.episode(7).await)
                .await
                .len(),
        ),
        "the extra keeps its file and its row",
    );
}

#[tokio::test]
async fn an_episode_whose_season_holds_only_an_extra_lands_in_the_seasons_folder() {
    let season = HeldSeason::seed(&[6, 7]).await;
    let extra = season.library.path().join("Breaking Bad/Extras/S03E06.mkv");
    seed_existing_file(
        &season.storage,
        &extra.to_string_lossy(),
        QualityTier::WebDl720p,
        &season.episodes(&[6]).await,
    )
    .await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    season
        .import(release, &[release], GrabbedBy::Cider, &[7])
        .await
        .expect("the episode lands");

    let landed = recorded_paths(&season.storage, season.episode(7).await).await;
    assert_eq!(
        vec![
            season
                .folder()
                .join("Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv")
                .display()
                .to_string()
        ],
        landed,
        "the episode lands in its season's folder, never beside the extra",
    );
}

#[tokio::test]
async fn a_picked_grab_keeps_the_gate_for_an_episode_it_does_not_cover() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let held = "Breaking Bad - S03E08 - Episode 8 Bluray-1080p.mkv";
    season.hold(held, QualityTier::BluRay1080p, &[8]).await;

    let outcomes = season
        .import(
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP",
            &[
                "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP",
                "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GRP",
            ],
            BY_HAND,
            &[7],
        )
        .await
        .expect("the pick lands");

    assert!(
        matches!(
            outcomes.as_slice(),
            [
                TvImportOutcome::Imported { .. },
                TvImportOutcome::NotAnUpgrade { .. },
            ]
        ),
        "the operator picked episode 7, so episode 8's file is weighed as any: {outcomes:?}",
    );
    assert_eq!(
        vec![
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                PICKED
            ),
            file(held, &[8], HELD),
        ],
        season.files().await,
        "the picked episode takes the copy and the other keeps its file",
    );
}

#[tokio::test]
async fn a_picked_episode_s_double_file_lands_beside_a_better_copy_of_the_episode_nobody_picked() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let better = "Breaking Bad - S03E08 - Episode 8 Bluray-1080p.mkv";
    season.hold(better, QualityTier::BluRay1080p, &[8]).await;

    season.import_double_picked_as("S03E07").await;

    assert_eq!(
        vec![file(DOUBLE, &[7, 8], PICKED), file(better, &[8], HELD),],
        season.files().await,
        "the pick fills its episode and the better copy of the other one stays",
    );
}

#[tokio::test]
async fn a_picked_episode_s_double_file_replaces_only_the_picked_episode_s_better_file() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let as_good = "Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv";
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            &[7],
        )
        .await;
    season.hold(as_good, QualityTier::WebDl1080p, &[8]).await;

    season.import_double_picked_as("S03E07").await;

    assert_eq!(
        vec![file(DOUBLE, &[7, 8], PICKED), file(as_good, &[8], HELD),],
        season.files().await,
        "the pick replaces its own episode's file; the other's goes only for a better copy",
    );
}

#[tokio::test]
async fn a_picked_episode_s_double_file_replaces_the_other_episode_s_worse_file() {
    let season = HeldSeason::seed(&[7, 8]).await;
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            &[7],
        )
        .await;
    season
        .hold(
            "Breaking Bad - S03E08 - Episode 8 WEBDL-720p.mkv",
            QualityTier::WebDl720p,
            &[8],
        )
        .await;

    season.import_double_picked_as("S03E07").await;

    assert_eq!(
        (
            vec![file(DOUBLE, &[7, 8], PICKED)],
            vec![EpisodeHistoryKind::Imported],
            vec![EpisodeHistoryKind::Imported],
        ),
        (
            season.files().await,
            season.history(7).await,
            season.history(8).await,
        ),
        "a better copy replaces the other episode's file, and a pick below one held file is \
         no upgrade",
    );
}

#[tokio::test]
async fn a_picked_pack_s_double_file_keeps_a_file_as_good_of_the_episode_it_does_not_cover() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let as_good = "Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv";
    season.hold(as_good, QualityTier::WebDl1080p, &[8]).await;

    season.import_double_picked_as("S03").await;

    assert_eq!(
        vec![file(DOUBLE, &[7, 8], PICKED), file(as_good, &[8], HELD),],
        season.files().await,
        "the pack fills its episode; the other's file goes only for a better copy",
    );
}

#[tokio::test]
async fn a_picked_episode_leaves_a_better_double_file_to_the_episode_nobody_picked() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let better = "Breaking Bad - S03E07-E08 Bluray-1080p.mkv";
    season.hold(better, QualityTier::BluRay1080p, &[7, 8]).await;

    season.import_double_picked_as("S03E07").await;

    assert_eq!(
        vec![file(better, &[8], HELD), file(DOUBLE, &[7, 8], PICKED)],
        season.files().await,
        "the picked episode leaves the older file, which stays for the other one",
    );
}

#[tokio::test]
async fn a_picked_download_s_other_file_of_an_episode_never_replaces_the_episode_it_landed() {
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    for other in [
        "Breaking.Bad.S03E07.Bloopers",
        "Breaking.Bad.S03E07.1080p.Commentary",
        "Breaking.Bad.S03E07.480p.WEB-DL.x264-GRP",
    ] {
        for (picked_as, covered) in [
            (release, vec![7]),
            ("Breaking.Bad.S03.1080p.WEB-DL.x264-GRP", vec![7, 8]),
        ] {
            let season = HeldSeason::seed(&[7, 8]).await;
            season.hold(name, QualityTier::WebDl1080p, &[7]).await;
            let grab_id = season.grab(picked_as, BY_HAND).await;

            season
                .import_grab(
                    grab_id,
                    picked_as,
                    &[(release, EPISODE), (other, EXTRA)],
                    &covered,
                )
                .await
                .expect("the pick lands");

            assert_eq!(
                vec![file(name, &[7], EPISODE)],
                season.files().await,
                "{other} of {picked_as} leaves the episode the download just landed",
            );
        }
    }
}

#[tokio::test]
async fn a_second_file_of_the_same_name_in_a_picked_download_is_no_upgrade_over_the_first() {
    let season = HeldSeason::seed(&[7]).await;
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let grab_id = season.grab(release, BY_HAND).await;

    let outcomes = season
        .import_grab(
            grab_id,
            release,
            &[
                (release, EPISODE),
                (
                    "Breaking.Bad.S03E07.Alternate.Ending.1080p.WEB-DL.x264-GRP",
                    EXTRA,
                ),
            ],
            &[7],
        )
        .await
        .expect("the pick lands");

    assert!(
        matches!(
            outcomes.as_slice(),
            [
                TvImportOutcome::Imported { .. },
                TvImportOutcome::NotAnUpgrade { .. }
            ]
        ),
        "the download's second file of the episode is no better than its first: {outcomes:?}",
    );
    assert_eq!(
        (
            vec![file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                EPISODE
            )],
            vec![EpisodeHistoryKind::Imported],
        ),
        (season.files().await, season.history(7).await),
        "the first file stays, and the second leaves no history row",
    );
}

#[tokio::test]
async fn a_download_s_files_land_largest_first_whoever_chose_it() {
    for by in [GrabbedBy::Cider, BY_HAND] {
        let season = HeldSeason::seed(&[7]).await;
        let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
        let grab_id = season.grab(release, by).await;

        season
            .import_grab(
                grab_id,
                release,
                &[
                    ("Breaking.Bad.S03E07.1080p.Commentary", EXTRA),
                    (release, EPISODE),
                ],
                &[7],
            )
            .await
            .expect("the download lands");

        assert_eq!(
            vec![file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                EPISODE
            )],
            season.files().await,
            "the commentary sorts first and never takes the episode's place: {by:?}",
        );
    }
}

#[tokio::test]
async fn a_picked_pack_named_by_its_episodes_leaves_an_episode_held_in_better_quality() {
    let better = "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv";
    for release in [
        "Breaking.Bad.S03E07-E08.1080p.WEB-DL.x264-GRP",
        "Breaking Bad / S3E7-8 of 8 [2010, WEB-DL 1080p] MVO + Original + Sub (Rus, Eng)",
        "Breaking.Bad.S03.(E07-08).COMPLETE.1080p.WEB-DL.x264-GRP",
    ] {
        let season = HeldSeason::seed(&[7, 8]).await;
        season.hold(better, QualityTier::BluRay1080p, &[7]).await;

        season
            .import(release, &PACK_OF_TWO, BY_HAND, &[7, 8])
            .await
            .expect("the pack lands");

        assert_eq!(
            vec![file(better, &[7], HELD), file(EPISODE_8, &[8], PICKED)],
            season.files().await,
            "{release} fills episode 8 and leaves the better episode 7",
        );
    }
}

#[tokio::test]
async fn a_pack_picked_from_an_episode_s_list_always_replaces_that_episode_alone() {
    let season = HeldSeason::seed(&[7, 8]).await;
    let better_8 = "Breaking Bad - S03E08 - Episode 8 Bluray-1080p.mkv";
    season
        .hold(
            "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            &[7],
        )
        .await;
    season.hold(better_8, QualityTier::BluRay1080p, &[8]).await;
    let by = season.pick_for(7).await;

    season
        .import(
            "Breaking.Bad.S03E07-E08.1080p.WEB-DL.x264-GRP",
            &PACK_OF_TWO,
            by,
            &[7, 8],
        )
        .await
        .expect("the pack lands");

    assert_eq!(
        vec![
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[7],
                PICKED
            ),
            file(better_8, &[8], HELD),
        ],
        season.files().await,
        "the episode whose list it was takes the copy, the other keeps its better file",
    );
}

#[tokio::test]
async fn a_picked_pack_weighs_a_file_the_profile_does_not_list_by_the_quality_ladder() {
    for (held, tier, stays) in [
        ("WEBDL-2160p", QualityTier::WebDl2160p, true),
        ("WEBDL-480p", QualityTier::WebDl480p, false),
        ("copy", QualityTier::Unknown, true),
    ] {
        let season = HeldSeason::seed(&[7, 8]).await;
        let name = format!("Breaking Bad - S03E07 - Episode 7 {held}.mkv");
        season.hold(&name, tier, &[7]).await;

        season
            .import(
                "Breaking.Bad.S03.1080p.WEB-DL.x264-GRP",
                &PACK_OF_TWO,
                BY_HAND,
                &[7, 8],
            )
            .await
            .expect("the pack lands");

        assert_eq!(
            stays,
            season.files().await.contains(&file(&name, &[7], HELD)),
            "a file of {tier:?} stays only when it is better or cider cannot tell",
        );
    }
}

#[tokio::test]
async fn an_older_pick_that_ends_later_leaves_the_newer_pick_s_file() {
    let newer = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    for older in [
        "Breaking.Bad.S03E07.720p.WEB-DL.x264-GRP",
        // The newer one's quality, so its file has the same name.
        "Breaking.Bad.S03E07.1080p.WEB-DL.x264-OTHER",
    ] {
        let season = HeldSeason::seed(&[7]).await;
        let older_grab = season.grab(older, BY_HAND).await;
        let newer_grab = season.grab(newer, BY_HAND).await;
        season
            .import_grab(newer_grab, newer, &[(newer, EPISODE)], &[7])
            .await
            .expect("the newer pick lands first");

        let outcomes = season
            .import_grab(older_grab, older, &[(older, PICKED)], &[7])
            .await
            .expect("the older pick is judged");

        assert!(
            matches!(outcomes.as_slice(), [TvImportOutcome::NotAnUpgrade { .. }]),
            "the older pick {older} no longer speaks for the episode: {outcomes:?}",
        );
        assert_eq!(
            (
                vec![file(
                    "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                    &[7],
                    EPISODE
                )],
                vec![EpisodeHistoryKind::Imported],
            ),
            (season.files().await, season.history(7).await),
            "the latest decision wins over {older}, which leaves no history row",
        );
    }
}

#[tokio::test]
async fn a_file_that_came_after_the_pick_keeps_the_gate() {
    let season = HeldSeason::seed(&[7]).await;
    let release = "Breaking.Bad.S03E07.720p.WEB-DL.x264-GRP";
    let grab_id = season.grab(release, BY_HAND).await;
    let later = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(later, QualityTier::WebDl1080p, &[7]).await;
    sqlx::query("UPDATE episode_files SET imported_at = 1001")
        .execute(season.storage.pool().write())
        .await
        .expect("the file is taken in after the pick");

    season
        .import_grab(grab_id, release, &[(release, PICKED)], &[7])
        .await
        .expect("the pick is judged");

    assert_eq!(
        vec![file(later, &[7], HELD)],
        season.files().await,
        "the operator picked before that file was there",
    );
}

#[tokio::test]
async fn a_landing_stopped_before_its_rename_is_finished_by_the_next_pass() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    let grab_id = season.grab(release, BY_HAND).await;
    let sized = season.folder().join("the source");
    write_video(&sized, EPISODE);
    let size = std::fs::metadata(&sized).expect("the source's size").len();
    std::fs::remove_file(&sized).expect("only its size was needed");
    sqlx::query("UPDATE episode_files SET grab_id = ?1, size_bytes = ?2")
        .bind(grab_id)
        .bind(i64::try_from(size).expect("a small file"))
        .execute(season.storage.pool().write())
        .await
        .expect("the pick is recorded and its file never took the name");
    std::fs::File::options()
        .write(true)
        .open(season.folder().join(name))
        .expect("the held file opens")
        .set_modified(SystemTime::UNIX_EPOCH)
        .expect("the held file is older than its new row");

    let outcomes = season
        .import_grab(grab_id, release, &[(release, EPISODE)], &[7])
        .await
        .expect("the next pass finishes the landing");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::Imported { .. }]),
        "the finished landing is told like any: {outcomes:?}",
    );
    assert_eq!(
        (vec![file(name, &[7], EPISODE)], Vec::new()),
        (season.files().await, season.history(7).await),
        "the picked file takes the name under the row it already had",
    );
}

#[tokio::test]
async fn a_landed_file_changed_on_disk_since_is_never_landed_over_again() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";
    let grab_id = season.grab(release, BY_HAND).await;
    let files = [(release, EPISODE)];
    season
        .import_grab(grab_id, release, &files, &[7])
        .await
        .expect("the pick lands");
    let landed = season.folder().join(name);
    std::fs::remove_file(&landed).expect("another tool takes the file");
    write_video(&landed, HELD);

    let outcomes = season
        .import_grab(grab_id, release, &files, &[7])
        .await
        .expect("the download is seen again");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::NotAnUpgrade { .. }]),
        "its landing was finished, so it is no better than the changed file: {outcomes:?}",
    );
    assert_eq!(
        vec![file(name, &[7], HELD)],
        season.files().await,
        "what the other tool wrote stays",
    );
}

#[tokio::test]
async fn a_picked_grab_that_covers_nothing_keeps_the_gate() {
    let season = HeldSeason::seed(&[7]).await;
    let held = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(held, QualityTier::WebDl1080p, &[7]).await;

    season
        .import(
            "Breaking Bad Complete Collection",
            &["Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP"],
            BY_HAND,
            &[],
        )
        .await
        .expect("the download is judged");

    assert_eq!(
        vec![file(held, &[7], HELD)],
        season.files().await,
        "a pick whose title names no season covers no episode, so it replaces no file as good",
    );
}

#[tokio::test]
async fn a_picked_grab_keeps_the_gate_for_a_file_of_another_series() {
    let season = HeldSeason::seed(&[7]).await;
    let other = seed_series(
        &season.storage,
        &season.library.path().join("other").to_string_lossy(),
        1_396,
        "The Wire",
        3,
        &[7],
    )
    .await;
    let other_episode = episode_id(&season.storage, other.series_id, 3, 7).await;
    let held = season
        .library
        .path()
        .join("other/The Wire/Season 03/The Wire - S03E07 - Episode 7 Bluray-1080p.mkv");
    seed_existing_file(
        &season.storage,
        &held.to_string_lossy(),
        QualityTier::BluRay1080p,
        &[other_episode],
    )
    .await;

    let outcomes = season
        .import(
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP",
            &["The.Wire.S03E07.1080p.WEB-DL.x264-GRP"],
            BY_HAND,
            &[7],
        )
        .await
        .expect("the download is judged");

    assert!(
        matches!(outcomes.as_slice(), [TvImportOutcome::NotAnUpgrade { .. }]),
        "a file of a series the operator did not pick for is weighed as any: {outcomes:?}",
    );
    assert_eq!(
        (true, 1),
        (
            held.exists(),
            recorded_paths(&season.storage, other_episode).await.len()
        ),
        "the other series keeps its better file",
    );
}

#[tokio::test]
async fn a_picked_episode_under_another_name_whose_record_fails_leaves_the_held_file() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 Bluray-1080p.mkv";
    season.hold(name, QualityTier::BluRay1080p, &[7]).await;
    sqlx::query(
        "CREATE TRIGGER refuse_history BEFORE INSERT ON episode_history
         BEGIN SELECT RAISE(ABORT, 'history refused'); END",
    )
    .execute(season.storage.pool().write())
    .await
    .expect("fail the import's record");
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    let refused = season.import(release, &[release], BY_HAND, &[7]).await;

    assert!(
        matches!(refused, Err(ImportError::Storage(_))),
        "the failed record fails the import: {refused:?}",
    );
    assert_eq!(
        vec![
            file(name, &[7], HELD),
            file(
                "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv",
                &[],
                PICKED
            ),
        ],
        season.files().await,
        "the held file keeps its bytes and its row beside the copy the next pass takes over",
    );
}

#[tokio::test]
async fn a_picked_episode_whose_record_fails_leaves_the_held_file_and_no_staged_copy() {
    let season = HeldSeason::seed(&[7]).await;
    let name = "Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv";
    season.hold(name, QualityTier::WebDl1080p, &[7]).await;
    sqlx::query(
        "CREATE TRIGGER refuse_history BEFORE INSERT ON episode_history
         BEGIN SELECT RAISE(ABORT, 'history refused'); END",
    )
    .execute(season.storage.pool().write())
    .await
    .expect("fail the import's record");
    let release = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GRP";

    let refused = season.import(release, &[release], BY_HAND, &[7]).await;

    assert!(
        matches!(refused, Err(ImportError::Storage(_))),
        "the failed record fails the import: {refused:?}",
    );
    assert_eq!(
        vec![file(name, &[7], HELD)],
        season.files().await,
        "the held file keeps its bytes and its row, and no staged copy is left beside it",
    );
}
