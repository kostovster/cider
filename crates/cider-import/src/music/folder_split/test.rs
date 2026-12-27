use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cider_core::{MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile, Storage,
};
use jiff::Timestamp;
use tempfile::TempDir;

use crate::AdoptionLock;
use crate::fs::cut;

use super::{SplitSummary, run};

const ALBUM_RG: &str = "eab4437c-b427-35ed-8cc6-60d364038b2f";
const SINGLE_RG: &str = "7a44cb00-8637-3545-ac71-627055754c71";
const OTHER_SINGLE_RG: &str = "dc93da0a-9d11-434b-9aa3-52d5a1aac581";
const FOLDER: &str = "Phuturistix/Feel It Out (2003)";

struct Library {
    _dir: TempDir,
    root: PathBuf,
    artist_id: i64,
}

struct Seeded {
    album_id: i64,
    tracks: Vec<i64>,
}

impl Library {
    fn path(&self, below: &str) -> PathBuf {
        self.root.join(below)
    }
}

// 2003-01-01T00:00:00Z.
fn in_2003() -> Timestamp {
    at(1_041_379_200)
}

async fn library(storage: &Storage) -> Library {
    let dir = TempDir::new().expect("library");
    let root = dir.path().to_path_buf();
    let root_row = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root.display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Lossless".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                upgrade_allowed: false,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let metadata_profile_id = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")[0]
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Phuturistix".to_owned(),
            sort_name: "Phuturistix".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id,
            quality_profile_id: profile.id,
            root_folder_id: root_row.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist");
    Library {
        _dir: dir,
        root,
        artist_id: artist.id,
    }
}

async fn seed(
    storage: &Storage,
    library: &Library,
    release_type: ReleaseType,
    mb_id: Option<&str>,
    files: &[(u16, &str)],
) -> Seeded {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: library.artist_id,
            mb_id: mb_id.map(|id| MbId::try_from(id).expect("mbid")),
            title: "Feel It Out".to_owned(),
            release_type,
            released_at: Some(in_2003()),
            monitored: true,
        })
        .await
        .expect("album");
    let mut tracks = Vec::with_capacity(files.len());
    for &(number, below) in files {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms: None,
            })
            .await
            .expect("track");
        record(storage, track.id, &library.path(below)).await;
        tracks.push(track.id);
    }
    Seeded {
        album_id: album.id,
        tracks,
    }
}

fn bytes_of(path: &Path) -> Vec<u8> {
    format!("audio of {}", path.display()).into_bytes()
}

async fn record(storage: &Storage, track_id: i64, path: &Path) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, bytes_of(path)).expect("write");
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id,
            path: path.display().to_string(),
            size_bytes: u64::try_from(bytes_of(path).len()).expect("size"),
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(2),
            grab_id: None,
        })
        .await
        .expect("record");
}

async fn album_and_single(storage: &Storage, library: &Library) -> (Seeded, Seeded) {
    let album = seed(
        storage,
        library,
        ReleaseType::Album,
        Some(ALBUM_RG),
        &[
            (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
            (2, "Phuturistix/Feel It Out (2003)/03 - Beautiful.flac"),
            (3, "Phuturistix/Feel It Out (2003)/04 - Cohiba.flac"),
        ],
    )
    .await;
    let single = seed(
        storage,
        library,
        ReleaseType::Single,
        Some(SINGLE_RG),
        &[(
            2,
            "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
        )],
    )
    .await;
    (album, single)
}

async fn split(storage: &Storage) -> SplitSummary {
    run(storage, &[], &AdoptionLock::default(), at(9_000)).await
}

async fn recorded(storage: &Storage, track_id: i64) -> Vec<String> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect()
}

fn names_in(folder: &Path) -> BTreeSet<String> {
    std::fs::read_dir(folder).map_or_else(
        |_| BTreeSet::new(),
        |entries| {
            entries
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        },
    )
}

fn summary(moved: usize, refused: usize) -> SplitSummary {
    SplitSummary { moved, refused }
}

async fn moved_events(storage: &Storage) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM activity_event WHERE kind = 'copy_settled' AND reason = 'moved'",
    )
    .fetch_one(storage.pool().read())
    .await
    .expect("events")
}

#[tokio::test]
async fn the_album_with_fewer_files_moves_into_its_own_marked_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (album, single) = album_and_single(&storage, &library).await;
    let shared = library.path(FOLDER);
    let before = names_in(&shared);
    let moved =
        library.path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");

    assert_eq!(summary(1, 0), split(&storage).await);

    assert_eq!(
        Some(bytes_of(&shared.join("02 - Feel It Out (Daluq mix).flac"))),
        std::fs::read(&moved).ok(),
        "the single's file is in its own folder",
    );
    assert_eq!(
        vec![moved.display().to_string()],
        recorded(&storage, single.tracks[0]).await,
    );
    let mut stays = before;
    stays.remove("02 - Feel It Out (Daluq mix).flac");
    assert_eq!(
        stays,
        names_in(&shared),
        "the album's files stay where they were"
    );
    for &track in &album.tracks {
        assert!(
            recorded(&storage, track).await[0].starts_with(&shared.display().to_string()),
            "the album's rows stay",
        );
    }
    assert_eq!(1, moved_events(&storage).await, "one moved event");
    storage.close().await;
}

#[tokio::test]
async fn a_second_run_moves_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    album_and_single(&storage, &library).await;
    split(&storage).await;

    assert_eq!(summary(0, 0), split(&storage).await);
    storage.close().await;
}

#[tokio::test]
async fn a_tie_keeps_the_older_album_and_a_same_type_pair_marks_the_release_group() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let older = seed(
        &storage,
        &library,
        ReleaseType::Single,
        Some(SINGLE_RG),
        &[
            (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
            (
                2,
                "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
            ),
        ],
    )
    .await;
    let newer = seed(
        &storage,
        &library,
        ReleaseType::Single,
        Some(OTHER_SINGLE_RG),
        &[
            (
                1,
                "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
            ),
            (
                2,
                "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Dub).flac",
            ),
        ],
    )
    .await;

    assert_eq!(summary(2, 0), split(&storage).await);

    assert_eq!(
        (
            vec![library.path(FOLDER).join("01 - Feel It Out.flac").display().to_string()],
            vec![
                library
                    .path("Phuturistix/Feel It Out (2003) [Single dc93da0a]/01 - Feel It Out (Edit).flac")
                    .display()
                    .to_string()
            ],
        ),
        (
            recorded(&storage, older.tracks[0]).await,
            recorded(&storage, newer.tracks[0]).await,
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_same_type_pair_with_no_release_group_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    seed(
        &storage,
        &library,
        ReleaseType::Single,
        None,
        &[
            (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
            (
                2,
                "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
            ),
        ],
    )
    .await;
    let newer = seed(
        &storage,
        &library,
        ReleaseType::Single,
        None,
        &[(
            1,
            "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
        )],
    )
    .await;

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        vec![
            library
                .path(FOLDER)
                .join("01 - Feel It Out (Edit).flac")
                .display()
                .to_string()
        ],
        recorded(&storage, newer.tracks[0]).await,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_moving_album_with_no_release_group_beside_one_of_its_type_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    seed(
        &storage,
        &library,
        ReleaseType::Single,
        Some(SINGLE_RG),
        &[
            (1, "Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
            (
                2,
                "Phuturistix/Feel It Out (2003)/02 - Feel It Out (Daluq mix).flac",
            ),
        ],
    )
    .await;
    let newer = seed(
        &storage,
        &library,
        ReleaseType::Single,
        None,
        &[(
            1,
            "Phuturistix/Feel It Out (2003)/01 - Feel It Out (Edit).flac",
        )],
    )
    .await;

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        vec![
            library
                .path(FOLDER)
                .join("01 - Feel It Out (Edit).flac")
                .display()
                .to_string()
        ],
        recorded(&storage, newer.tracks[0]).await,
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_whose_new_name_another_file_holds_is_refused_and_that_file_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let foreign =
        library.path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");
    std::fs::create_dir_all(foreign.parent().expect("folder")).expect("mkdir");
    std::fs::write(&foreign, b"another file").expect("write");

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        (
            Some(b"another file".to_vec()),
            vec![
                library
                    .path(FOLDER)
                    .join("02 - Feel It Out (Daluq mix).flac")
                    .display()
                    .to_string()
            ],
        ),
        (
            std::fs::read(&foreign).ok(),
            recorded(&storage, single.tracks[0]).await,
        ),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_new_name_a_stopped_pass_linked_finishes_the_move() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let old = library
        .path(FOLDER)
        .join("02 - Feel It Out (Daluq mix).flac");
    let new =
        library.path("Phuturistix/Feel It Out (2003) [Single]/02 - Feel It Out (Daluq mix).flac");
    std::fs::create_dir_all(new.parent().expect("folder")).expect("mkdir");
    std::fs::hard_link(&old, &new).expect("placed by a stopped pass");

    assert_eq!(summary(1, 0), split(&storage).await);

    assert_eq!(
        (false, vec![new.display().to_string()]),
        (old.exists(), recorded(&storage, single.tracks[0]).await),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_split_stopped_at_any_step_is_finished_at_the_next_start() {
    const OLD: &str = "02 - Feel It Out (Daluq mix).flac";
    let mut steps = 0;
    loop {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let (_album, single) = album_and_single(&storage, &library).await;
        let audio = bytes_of(&library.path(FOLDER).join(OLD));
        let read = async || {
            let path = recorded(&storage, single.tracks[0]).await.remove(0);
            std::fs::read(path).ok()
        };

        let ended = cut::after(steps, split(&storage)).await;

        assert_eq!(Some(&audio), read().await.as_ref(), "cut at step {steps}");
        split(&storage).await;
        assert_eq!(
            (
                Some(audio),
                BTreeSet::from(
                    [
                        "01 - Feel It Out.flac",
                        "03 - Beautiful.flac",
                        "04 - Cohiba.flac"
                    ]
                    .map(str::to_owned)
                ),
                BTreeSet::from([OLD.to_owned()]),
                Vec::<i64>::new(),
            ),
            (
                read().await,
                names_in(&library.path(FOLDER)),
                names_in(&library.path("Phuturistix/Feel It Out (2003) [Single]")),
                storage.left_names().albums().await.expect("the names"),
            ),
            "cut at step {steps}",
        );
        storage.close().await;
        if ended.is_some() {
            break;
        }
        steps += 1;
    }
    assert!(8 < steps, "{steps}: the split was hardly cut");
}

#[tokio::test]
async fn an_old_name_on_a_disk_that_is_not_there_waits_for_the_start_it_is_back() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let old = library
        .path(FOLDER)
        .join("02 - Feel It Out (Daluq mix).flac");
    let mut steps = 0;
    // Until the move is on record and its old name still there.
    while recorded(&storage, single.tracks[0]).await == [old.display().to_string()] {
        let ended = cut::after(steps, split(&storage)).await;
        assert_eq!(None, ended, "the split stops before its end");
        steps += 1;
    }
    assert!(old.exists(), "the split stopped before the old name went");
    let (mounted, away) = (library.path("Phuturistix"), library.path("away"));
    std::fs::rename(&mounted, &away).expect("the disk goes");

    split(&storage).await;

    assert_eq!(
        vec![single.album_id],
        storage.left_names().albums().await.expect("the names"),
    );
    std::fs::rename(&away, &mounted).expect("the disk is back");
    split(&storage).await;
    assert!(!old.exists(), "the old name goes once its disk is there");
    storage.close().await;
}

#[tokio::test]
async fn a_recorded_size_disagreeing_with_disk_still_moves_and_records_the_size_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    sqlx::query("UPDATE track_files SET size_bytes = size_bytes + 7 WHERE track_id = ?1")
        .bind(single.tracks[0])
        .execute(storage.pool().write())
        .await
        .expect("size");

    assert_eq!(summary(1, 0), split(&storage).await);

    let file = storage
        .track_files()
        .by_track(single.tracks[0])
        .await
        .expect("files")
        .remove(0);
    assert_eq!(
        std::fs::metadata(&file.path).expect("moved").len(),
        file.size_bytes,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_symlinked_file_refuses_its_album() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let old = library
        .path(FOLDER)
        .join("02 - Feel It Out (Daluq mix).flac");
    let elsewhere = library.path("elsewhere.flac");
    std::fs::rename(&old, &elsewhere).expect("move away");
    std::os::unix::fs::symlink(&elsewhere, &old).expect("symlink");

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        vec![old.display().to_string()],
        recorded(&storage, single.tracks[0]).await,
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_holding_a_file_outside_the_shared_folder_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: single.album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 3,
            title: "Elsewhere".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    record(
        &storage,
        track.id,
        &library.path("Phuturistix/Feel It Out/03 - Elsewhere.flac"),
    )
    .await;

    assert_eq!(summary(0, 1), split(&storage).await);
    storage.close().await;
}

#[tokio::test]
async fn a_refused_record_leaves_no_new_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    sqlx::query(
        "CREATE TRIGGER refuse_move BEFORE UPDATE ON track_files \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("trigger");

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        (
            false,
            vec![
                library
                    .path(FOLDER)
                    .join("02 - Feel It Out (Daluq mix).flac")
                    .display()
                    .to_string()
            ],
        ),
        (
            library
                .path("Phuturistix/Feel It Out (2003) [Single]")
                .exists(),
            recorded(&storage, single.tracks[0]).await,
        ),
        "no new name and no marked folder are left",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_file_landing_on_the_moving_album_during_the_pass_refuses_it_until_the_next() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let planned = super::plan(&storage).await.expect("plan");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: single.album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Feel It Out".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    let landed = library.path(FOLDER).join("01 - Feel It Out (Single).flac");
    record(&storage, track.id, &landed).await;

    let refused = super::execute(&storage, &planned, at(9_000)).await;
    let unmoved = recorded(&storage, single.tracks[0]).await;
    let next = split(&storage).await;

    assert_eq!(
        (
            summary(0, 1),
            vec![
                library
                    .path(FOLDER)
                    .join("02 - Feel It Out (Daluq mix).flac")
                    .display()
                    .to_string()
            ],
            summary(2, 0),
            vec![
                library
                    .path("Phuturistix/Feel It Out (2003) [Single]/01 - Feel It Out (Single).flac")
                    .display()
                    .to_string()
            ],
        ),
        (refused, unmoved, next, recorded(&storage, track.id).await),
    );
    storage.close().await;
}

#[tokio::test]
async fn a_marked_folder_on_a_disk_that_refuses_the_link_refuses_its_album() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (_album, single) = album_and_single(&storage, &library).await;
    let other_disk = TempDir::new_in(shm).expect("a folder on another disk");
    let old = library
        .path(FOLDER)
        .join("02 - Feel It Out (Daluq mix).flac");
    if std::fs::hard_link(&old, other_disk.path().join("probe")).is_ok() {
        return;
    }
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: other_disk.path().display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("the other disk is a library folder too");
    std::os::unix::fs::symlink(
        other_disk.path(),
        library.path("Phuturistix/Feel It Out (2003) [Single]"),
    )
    .expect("the marked folder lies on the other disk");

    assert_eq!(summary(0, 1), split(&storage).await);

    assert_eq!(
        (
            BTreeSet::new(),
            Some(bytes_of(&old)),
            vec![old.display().to_string()]
        ),
        (
            names_in(other_disk.path()),
            std::fs::read(&old).ok(),
            recorded(&storage, single.tracks[0]).await,
        ),
        "no song is copied to the other disk; the album stays as it was",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_artist_folder_leading_out_of_the_root_refuses_its_album_and_another_moves() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    album_and_single(&storage, &library).await;
    let outside = TempDir::new().expect("outside");
    let other = storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Caribou".to_owned(),
            sort_name: "Caribou".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: storage.metadata_profiles().list().await.expect("profiles")[0].id,
            quality_profile_id: storage
                .artists()
                .by_id(library.artist_id)
                .await
                .expect("artist reads")
                .expect("artist")
                .quality_profile_id,
            root_folder_id: storage.root_folders().list().await.expect("roots")[0].id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist");
    std::os::unix::fs::symlink(outside.path(), library.path("Caribou")).expect("symlink");
    let elsewhere = Library {
        _dir: TempDir::new().expect("unused"),
        root: library.root.clone(),
        artist_id: other.id,
    };
    seed(
        &storage,
        &elsewhere,
        ReleaseType::Album,
        Some("224850e8-6a9d-4351-8401-1ec2d3585219"),
        &[
            (1, "Caribou/Feel It Out (2003)/01 - Honey.flac"),
            (2, "Caribou/Feel It Out (2003)/02 - Volume.flac"),
        ],
    )
    .await;
    seed(
        &storage,
        &elsewhere,
        ReleaseType::Single,
        Some("262955df-6d4f-4b6b-9945-d244fc48c075"),
        &[(1, "Caribou/Feel It Out (2003)/01 - Honey (Edit).flac")],
    )
    .await;

    assert_eq!(summary(1, 1), split(&storage).await);
    storage.close().await;
}
