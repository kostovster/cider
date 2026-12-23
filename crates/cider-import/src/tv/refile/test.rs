#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{
    Episode, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    SeriesStatus, TvdbId,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    ActivitySubject, AutoUnmonitorReason, GrabTarget, GrabbedBy, NewEpisode, NewEpisodeFile,
    NewGrab, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, Storage,
};
use tempfile::TempDir;

use super::{RefileSummary, run};
use crate::AdoptionLock;
use crate::naming::episode_destination_path;

const SERIES: &str = "Great Greek Myths";

// TMDB's season 1 of Great Greek Myths.
const TITLES: [&str; 20] = [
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
];

// ROKU's titles of its S01E01-E13, which production imported by number.
const ROKU: [&str; 13] = [
    "Zeus.and.the.Conquest.of.Power",
    "Zeus.in.Love",
    "Hades.A.Reluctant.King",
    "Orpheus.A.Hymn.of.Impossible.Love",
    "Theseus.The.Ravages.of.Oversight",
    "Prometheus.The.Rebel.of.Olympus",
    "Apollo.Shadow.and.Light",
    "Dionysus.An.Outsider.in.the.City",
    "Dedalus.and.Icarus.A.Shattered.Dream",
    "Athena.Armed.Wisdom",
    "Aphrodite.Dictated.by.Desire",
    "Hermes.The.Impenetrable.Messenger",
    "Psyche.Beauty.and.the.Beast",
];

// The episode each ROKU number's content is, by its title: one cycle
// (3, 4, 13, 11, 7, 6) and two chains (12, 9, 17 and 10, 5, 16).
const TITLED: [(u16, u16); 13] = [
    (1, 1),
    (2, 2),
    (3, 4),
    (4, 13),
    (5, 16),
    (6, 3),
    (7, 6),
    (8, 8),
    (9, 17),
    (10, 5),
    (11, 7),
    (12, 9),
    (13, 11),
];

struct Library {
    _dir: TempDir,
    root: PathBuf,
    episodes: Vec<Episode>,
}

impl Library {
    // The scheme's name of season 1 episode `number`.
    fn name_of(&self, number: u16) -> PathBuf {
        episode_destination_path(
            &self.root,
            SERIES,
            1,
            &[number],
            Some(TITLES[usize::from(number) - 1]),
            QualityTier::WebDl1080p,
            "mkv",
        )
    }

    fn episode(&self, number: u16) -> i64 {
        self.episodes
            .iter()
            .find(|episode| episode.number == number)
            .expect("episode")
            .id
    }
}

fn roku(number: u16) -> String {
    format!(
        "Great.Greek.Myths.2015.S01E{number:02}.{}.1080p.ROKU.WEB-DL.AAC2.0.H.264",
        ROKU[usize::from(number) - 1]
    )
}

fn roku_imported_by_number() -> Vec<(u16, String)> {
    (1..=13).map(|number| (number, roku(number))).collect()
}

// Each file's own bytes, of its own length.
fn content(number: u16) -> Vec<u8> {
    format!("content of S01E{number:02} ")
        .repeat(usize::from(number))
        .into_bytes()
}

fn read(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

// Season 1 of the series, and for each `(number, release)` a file of
// `content(number)` recorded on that episode under its scheme name,
// landed by a grab of `release`.
async fn seed(storage: &Storage, files: &[(u16, String)]) -> Library {
    let dir = TempDir::new().expect("library");
    let root = dir.path().to_path_buf();
    let root_row = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root.display().to_string(),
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
                allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(318_970_i64).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: SERIES.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2015),
            status: SeriesStatus::Ended,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root_row.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    let mut episodes = Vec::new();
    for (number, title) in (1..).zip(TITLES) {
        episodes.push(
            storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: None,
                    title: Some(title.to_owned()),
                    aired_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("episode"),
        );
    }
    let library = Library {
        _dir: dir,
        root,
        episodes,
    };
    for (number, release) in files {
        record_grabbed_file(storage, &library, series.id, *number, release).await;
    }
    library
}

async fn record_grabbed_file(
    storage: &Storage,
    library: &Library,
    series_id: i64,
    number: u16,
    release: &str,
) {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{release}"),
            title: release.to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some(format!("hash-{number}")),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: 2_000,
        })
        .await
        .expect("grab");
    let path = library.name_of(number);
    std::fs::create_dir_all(path.parent().expect("season folder")).expect("mkdir");
    std::fs::write(&path, content(number)).expect("write");
    let file = storage
        .episode_files()
        .create(&NewEpisodeFile {
            path: path.display().to_string(),
            size_bytes: u64::try_from(content(number).len()).expect("size"),
            quality: Some(QualityTier::WebDl1080p),
            parsed: None,
            imported_at: at(3_000),
            grab_id: Some(grab.id),
        })
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[library.episode(number)])
        .await
        .expect("attach");
}

async fn refile(storage: &Storage) -> RefileSummary {
    run(storage, &[], &AdoptionLock::default(), at(9_000)).await
}

async fn recorded(storage: &Storage, library: &Library, number: u16) -> Vec<String> {
    storage
        .episode_files()
        .for_episode(library.episode(number))
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

// Every name in the season folder, staging leftovers included.
fn season_folder(library: &Library) -> BTreeSet<String> {
    std::fs::read_dir(library.name_of(1).parent().expect("season folder"))
        .expect("read season folder")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn summary(moved: usize, refused: usize) -> RefileSummary {
    RefileSummary {
        moved,
        refused,
        skipped: 0,
    }
}

async fn assert_titled(storage: &Storage, library: &Library) {
    for (number, titled) in TITLED {
        assert_eq!(
            Some(content(number)),
            read(&library.name_of(titled)),
            "ROKU S01E{number:02}'s content is under E{titled:02}'s name",
        );
        assert_eq!(
            vec![library.name_of(titled).display().to_string()],
            recorded(storage, library, titled).await,
            "E{titled:02} records its one file",
        );
    }
}

#[tokio::test]
async fn the_great_greek_myths_cycle_and_chains_land_each_file_on_its_titled_episode() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    let tartarus_id = library.episode(10);
    storage
        .activity_events()
        .auto_unmonitor(
            ActivitySubject::Episode(tartarus_id),
            AutoUnmonitorReason::CutoffReached,
            at(4_000),
        )
        .await
        .expect("auto-unmonitor E10");

    assert_eq!(summary(10, 0), refile(&storage).await, "ten files move");

    assert_titled(&storage, &library).await;
    for emptied in [10, 12] {
        assert!(
            read(&library.name_of(emptied)).is_none(),
            "E{emptied:02}'s old name is gone"
        );
        assert!(
            recorded(&storage, &library, emptied).await.is_empty(),
            "E{emptied:02} is left for its own release",
        );
    }
    assert_eq!(
        13,
        season_folder(&library).len(),
        "thirteen files and no staging leftover"
    );
    let tartarus = storage
        .episodes()
        .by_id(tartarus_id)
        .await
        .expect("E10")
        .expect("present");
    assert!(
        tartarus.monitored,
        "E10, which cider unmonitored, is monitored again once it has no file",
    );
    let moved: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM activity_event WHERE kind = 'copy_settled' AND reason = 'moved'",
    )
    .fetch_one(storage.pool().read())
    .await
    .expect("events");
    assert_eq!(10, moved, "one moved event per file, on its new episode");
    let hades = storage
        .episode_history()
        .by_episode(library.episode(4))
        .await
        .expect("history");
    assert!(
        hades
            .iter()
            .any(|row| row.kind == cider_core::EpisodeHistoryKind::Imported
                && row.created_at == at(9_000)),
        "E04 records the file it took: {hades:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_second_run_moves_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    refile(&storage).await;

    assert_eq!(summary(0, 0), refile(&storage).await);

    assert_titled(&storage, &library).await;
    storage.close().await;
}

#[tokio::test]
async fn a_refused_record_leaves_no_new_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    let before = season_folder(&library);
    sqlx::query(
        "CREATE TRIGGER refuse_relink BEFORE UPDATE ON episode_file_episodes \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("trigger");

    assert_eq!(summary(0, 10), refile(&storage).await);

    assert_eq!(
        before,
        season_folder(&library),
        "no new name and no staged copy"
    );
    for number in 1..=13 {
        assert_eq!(
            Some(content(number)),
            read(&library.name_of(number)),
            "E{number:02} keeps its file",
        );
        assert_eq!(
            vec![library.name_of(number).display().to_string()],
            recorded(&storage, &library, number).await,
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn a_name_a_stopped_pass_linked_is_finished() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    std::fs::hard_link(library.name_of(5), library.name_of(16)).expect("pre-placed E16");

    assert_eq!(summary(10, 0), refile(&storage).await);

    assert_titled(&storage, &library).await;
    storage.close().await;
}

#[tokio::test]
async fn a_recorded_size_disagreeing_with_disk_refuses_the_series() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    sqlx::query("UPDATE episode_files SET size_bytes = size_bytes + 1 WHERE path = ?1")
        .bind(library.name_of(1).display().to_string())
        .execute(storage.pool().write())
        .await
        .expect("size");
    let before = season_folder(&library);

    assert_eq!(summary(0, 10), refile(&storage).await);

    assert_eq!(before, season_folder(&library));
    for number in 1..=13 {
        assert_eq!(Some(content(number)), read(&library.name_of(number)));
    }
    storage.close().await;
}

#[tokio::test]
async fn an_episode_keeping_a_file_that_does_not_move_is_left_alone() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(&storage, &roku_imported_by_number()).await;
    let adopted = library
        .root
        .join(SERIES)
        .join("Season 01")
        .join("E16 adopted.mkv");
    std::fs::write(&adopted, b"adopted by the scan").expect("write");
    let file = storage
        .episode_files()
        .create(&NewEpisodeFile {
            path: adopted.display().to_string(),
            size_bytes: 19,
            quality: Some(QualityTier::WebDl1080p),
            parsed: None,
            imported_at: at(3_000),
            grab_id: None,
        })
        .await
        .expect("adopted file");
    storage
        .episode_files()
        .attach(file.id, &[library.episode(16)])
        .await
        .expect("attach");

    assert_eq!(
        summary(8, 2),
        refile(&storage).await,
        "Theseus cannot take E16, so Athena cannot take E05",
    );

    for stays in [5, 10] {
        assert_eq!(
            Some(content(stays)),
            read(&library.name_of(stays)),
            "E{stays:02} keeps its file",
        );
    }
    for (number, titled) in TITLED
        .into_iter()
        .filter(|(number, _)| ![5, 10].contains(number))
    {
        assert_eq!(Some(content(number)), read(&library.name_of(titled)));
    }
    assert_eq!(
        vec![adopted.display().to_string()],
        recorded(&storage, &library, 16).await
    );
    storage.close().await;
}

#[tokio::test]
async fn pack_and_untitled_grab_files_stay() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = seed(
        &storage,
        &[
            (
                1,
                "Great.Greek.Myths.2015.S01.1080p.ROKU.WEB-DL.AAC2.0.H.264".to_owned(),
            ),
            (
                2,
                "Great.Greek.Myths.2015.S01E03.1080p.ROKU.WEB-DL.AAC2.0.H.264".to_owned(),
            ),
        ],
    )
    .await;

    assert_eq!(summary(0, 0), refile(&storage).await);

    for number in [1, 2] {
        assert_eq!(Some(content(number)), read(&library.name_of(number)));
        assert_eq!(
            vec![library.name_of(number).display().to_string()],
            recorded(&storage, &library, number).await,
        );
    }
    storage.close().await;
}
