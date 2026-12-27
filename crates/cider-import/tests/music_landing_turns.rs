#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cider_core::{
    Album, AlbumEdition, GrabTargetKind, MbId, MediaType, QualityTier, ReleaseType, Track,
};
use cider_import::music::{
    AlbumMatchHint, CoveredTrack, FileMapping, ItemHint, Listings, MappedOutcome,
    MusicImportOutcome, MusicImportPipeline,
};
use cider_import::{AdoptionLock, ImportError};
use cider_storage::test_util::{TestStorage, at, new_grab, quality_profile, storage};
use cider_storage::{
    EditionRewrite, EditionTrack, GrabTarget, KeptTrack, NewAlbum, NewGrab, Relocation,
    SettledUnit, Storage,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::media_files::{self, AudioTags};
use lofty::file::TaggedFileExt as _;
use lofty::tag::{Accessor, TagType};
use tempfile::TempDir;
use tokio::task::JoinHandle;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files::{record, recorded};

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const LENGTH_MS: u64 = 200_000;
const HANDLE: &str = "hash-landing";
const TITLES: [&str; 3] = ["Airbag", "Lucky", "Lull"];
const OLD_FOLDER: &str = "Radiohead/ok computer rip";
const NEW_FOLDER: &str = "Radiohead/OK Computer";

struct Library {
    storage: Storage,
    root: TempDir,
    album: Album,
    tracks: Vec<Track>,
    adoptions: AdoptionLock,
    _db: TempDir,
}

impl Library {
    async fn new() -> Arc<Self> {
        let TestStorage { storage, dir: db } = storage().await;
        let root = TempDir::new().expect("library root");
        let artist_id = music::seed_artist(
            &storage,
            ArtistSpec {
                root: root.path(),
                profile: Profile::Own(quality_profile(
                    "Lossless",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                )),
                metadata: MetadataProfile::FirstListed,
                name: "Radiohead",
                sort_name: "Radiohead",
                mb_id: Some(ARTIST_MB),
            },
        )
        .await;
        let tracks =
            [(1, TITLES[0]), (2, TITLES[1]), (3, TITLES[2])].map(|(number, title)| TrackSpec {
                disc: 1,
                number,
                title,
                length_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
                recording: None,
            });
        let seeded = music::seed_album(
            &storage,
            artist_id,
            &AlbumSpec {
                title: "OK Computer",
                mb_id: Some(ALBUM_RG),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
                tracks: &tracks,
            },
        )
        .await;
        Arc::new(Self {
            storage,
            root,
            album: seeded.album,
            tracks: seeded.tracks,
            adoptions: AdoptionLock::default(),
            _db: db,
        })
    }

    fn at(&self, folder: &str, name: &str) -> PathBuf {
        self.root.path().join(folder).join(name)
    }

    async fn holds(&self, track: usize, path: &Path) {
        flac(path, track);
        record(
            &self.storage,
            self.tracks[track].id,
            path,
            QualityTier::Flac,
        )
        .await;
    }

    async fn move_album(&self) {
        let files = self
            .storage
            .track_files()
            .by_album(self.album.id)
            .await
            .expect("the files read");
        std::fs::create_dir_all(self.root.path().join(NEW_FOLDER)).expect("the new folder");
        let mut relocations = Vec::new();
        for file in files {
            let old = PathBuf::from(&file.path);
            let new = self
                .root
                .path()
                .join(NEW_FOLDER)
                .join(old.file_name().expect("a file name"));
            std::fs::rename(&old, &new).expect("the file moves");
            relocations.push(Relocation {
                size_bytes: file.size_bytes,
                path: new.display().to_string(),
                file,
            });
        }
        std::fs::remove_dir(self.root.path().join(OLD_FOLDER)).expect("the old folder goes");
        assert!(
            self.storage
                .track_files()
                .record_settled(&SettledUnit {
                    album_id: self.album.id,
                    landed: &[],
                    replacements: &[],
                    relocations: &relocations,
                    reassignments: &[],
                    removals: &[],
                    settled: &[],
                    monitors_album: false,
                    at: at(4_000),
                })
                .await
                .expect("the rows move"),
            "every row still is as read",
        );
    }

    async fn keep_lucky_alone_at_five(&self) {
        let rewrite = EditionRewrite {
            edition: AlbumEdition::Standard,
            kept: vec![KeptTrack {
                id: self.tracks[1].id,
                to: EditionTrack {
                    mb_id: None,
                    disc_number: 1,
                    track_number: 5,
                    title: "Lucky".to_owned(),
                    duration_ms: None,
                    artist_credit: None,
                    optional: false,
                },
            }],
            dropped: vec![self.tracks[0].id, self.tracks[2].id],
            added: Vec::new(),
        };
        assert!(
            self.storage
                .tracks()
                .rewrite_edition(self.album.id, &rewrite, at(4_000))
                .await
                .expect("the tracklist is rewritten"),
            "the album lists the tracks the rewrite was planned for",
        );
    }

    async fn grabbed_alone(&self, tracks: &[usize]) -> ItemHint {
        let grab = self
            .storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(HANDLE.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: self.album.id,
                }),
                ..new_grab("release", "the release", 1_000)
            })
            .await
            .expect("the grab");
        ItemHint {
            album_id: self.album.id,
            grab_id: grab.id,
            covered: tracks
                .iter()
                .map(|&track| CoveredTrack {
                    track_id: self.tracks[track].id,
                    file: format!("{}.flac", TITLES[track]),
                })
                .collect(),
        }
    }

    async fn paths(&self) -> Vec<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for track in &self.tracks {
            paths.push(
                recorded(&self.storage, track.id)
                    .await
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
            );
        }
        paths
    }

    fn files_on_disk(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.root.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).expect("the folder reads") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found.sort();
        found
    }
}

fn flac(path: &Path, track: usize) {
    media_files::write_tagged(
        path,
        &media_files::flac(Duration::from_millis(LENGTH_MS), 16, 44_100).expect("a FLAC stream"),
        TagType::VorbisComments,
        &AudioTags {
            track: Some(u32::try_from(track + 1).expect("fits")),
            title: Some(TITLES[track]),
            artist: Some("Radiohead"),
            album: Some("OK Computer"),
            ..AudioTags::default()
        },
    );
}

fn download(tracks: &[usize]) -> (TempDir, FakeDownloadClient) {
    let dir = TempDir::new().expect("download dir");
    let release = dir.path().join("release");
    for &track in tracks {
        flac(&release.join(format!("{}.flac", TITLES[track])), track);
    }
    let client = FakeDownloadClient::completed(HANDLE, "the release", release);
    client.set_default_save_path(dir.path().to_path_buf());
    (dir, client)
}

fn import(
    library: &Arc<Library>,
    client: FakeDownloadClient,
) -> JoinHandle<Result<Vec<MusicImportOutcome>, ImportError>> {
    let library = Arc::clone(library);
    tokio::spawn(async move {
        let (bus, _dispatch) = common::quiet_bus();
        MusicImportPipeline::new(&library.storage, &bus, &[], library.adoptions.clone())
            .on_download_complete(
                &client,
                HANDLE,
                &AlbumMatchHint {
                    album_id: Some(library.album.id),
                    grab_id: None,
                },
                Listings::StoredOnly,
                at(5_000),
            )
            .await
    })
}

async fn waits<T>(import: &JoinHandle<T>) -> bool {
    const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
    for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
        if import.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    !import.is_finished()
}

#[tokio::test]
async fn a_song_landing_after_its_album_moved_lands_in_the_new_folder() {
    let library = Library::new().await;
    library
        .holds(0, &library.at(OLD_FOLDER, "01 - Airbag.flac"))
        .await;
    let (_download, client) = download(&[1]);
    let turn = library.adoptions.turn().await;

    let landing = import(&library, client);
    let waited = waits(&landing).await;
    library.move_album().await;
    drop(turn);
    landing
        .await
        .expect("the import joins")
        .expect("the import runs");

    assert_eq!(
        (
            true,
            vec![
                vec![library.at(NEW_FOLDER, "01 - Airbag.flac")],
                vec![library.at(NEW_FOLDER, "02 - Lucky.flac")],
                Vec::new(),
            ],
            false,
        ),
        (
            waited,
            library.paths().await,
            library.root.path().join(OLD_FOLDER).exists(),
        ),
        "the landing waits for the turn, reads the folder on it and never makes the old one again",
    );
}

#[tokio::test]
async fn a_song_imported_by_hand_after_its_album_moved_lands_in_the_new_folder() {
    let library = Library::new().await;
    library
        .holds(0, &library.at(OLD_FOLDER, "01 - Airbag.flac"))
        .await;
    let (_download, client) = download(&[1]);
    let turn = library.adoptions.turn().await;

    let landing = tokio::spawn({
        let library = Arc::clone(&library);
        async move {
            let (bus, _dispatch) = common::quiet_bus();
            let pipeline =
                MusicImportPipeline::new(&library.storage, &bus, &[], library.adoptions.clone());
            let listed = pipeline
                .download_files(&client, HANDLE, library.album.id)
                .await
                .expect("the download lists its file");
            pipeline
                .import_mapped(
                    &client,
                    HANDLE,
                    library.album.id,
                    None,
                    &[FileMapping {
                        index: listed[0].index,
                        token: listed[0].token.clone(),
                        track_id: library.tracks[1].id,
                    }],
                    at(5_000),
                )
                .await
                .expect("the import runs")
        }
    });
    let waited = waits(&landing).await;
    library.move_album().await;
    drop(turn);
    let landed = landing.await.expect("the import joins");

    assert_eq!(
        (
            true,
            vec![MappedOutcome::Imported],
            vec![library.at(NEW_FOLDER, "02 - Lucky.flac")],
            false,
        ),
        (
            waited,
            landed.files.iter().map(|file| file.outcome).collect(),
            library.paths().await.swap_remove(1),
            library.root.path().join(OLD_FOLDER).exists(),
        ),
        "the manual import's landing waits for the turn and reads the folder on it",
    );
}

// The lock is fair, so a holder that asks while the pass waits for its first
// file gets its turn between that file and the next.
#[tokio::test]
async fn an_album_moved_between_two_files_of_a_pass_takes_the_later_one_along() {
    let library = Library::new().await;
    library
        .holds(0, &library.at(OLD_FOLDER, "01 - Airbag.flac"))
        .await;
    let (_download, client) = download(&[1, 2]);
    let turn = library.adoptions.turn().await;
    let landing = import(&library, client);
    let waited = waits(&landing).await;
    let moving = tokio::spawn({
        let library = Arc::clone(&library);
        async move {
            let _turn = library.adoptions.turn().await;
            let before = library.paths().await;
            library.move_album().await;
            before
        }
    });
    let queued = waits(&moving).await;

    drop(turn);
    let before = moving.await.expect("the move joins");
    landing
        .await
        .expect("the import joins")
        .expect("the import runs");

    assert_eq!(
        (
            (true, true),
            vec![
                vec![library.at(OLD_FOLDER, "01 - Airbag.flac")],
                vec![library.at(OLD_FOLDER, "02 - Lucky.flac")],
                Vec::new(),
            ],
            vec![
                vec![library.at(NEW_FOLDER, "01 - Airbag.flac")],
                vec![library.at(NEW_FOLDER, "02 - Lucky.flac")],
                vec![library.at(NEW_FOLDER, "03 - Lull.flac")],
            ],
            false,
        ),
        (
            (waited, queued),
            before,
            library.paths().await,
            library.root.path().join(OLD_FOLDER).exists(),
        ),
        "the first file lands in the folder of its moment, the second in the one the album \
         moved to",
    );
}

#[tokio::test]
async fn an_album_named_alike_added_after_the_first_file_moves_no_later_file_of_the_pass() {
    let library = Library::new().await;
    let (_download, client) = download(&[1, 2]);
    let turn = library.adoptions.turn().await;
    let landing = import(&library, client);
    let waited = waits(&landing).await;
    let adding = tokio::spawn({
        let library = Arc::clone(&library);
        async move {
            let _turn = library.adoptions.turn().await;
            let before = library.files_on_disk();
            library
                .storage
                .albums()
                .create(&NewAlbum {
                    artist_id: library.album.artist_id,
                    mb_id: Some(
                        MbId::try_from("7a44cb00-8637-3545-ac71-627055754c71").expect("mbid"),
                    ),
                    title: "OK Computer".to_owned(),
                    release_type: ReleaseType::Single,
                    released_at: None,
                    monitored: true,
                })
                .await
                .expect("the single is added");
            before
        }
    });
    let queued = waits(&adding).await;

    drop(turn);
    let before = adding.await.expect("the add joins");
    landing
        .await
        .expect("the import joins")
        .expect("the import runs");

    let first = library.at("Radiohead/OK Computer", "02 - Lucky.flac");
    assert_eq!(
        (
            (true, true),
            vec![first.clone()],
            vec![first, library.at("Radiohead/OK Computer", "03 - Lull.flac")],
        ),
        ((waited, queued), before, library.files_on_disk()),
        "the album's first file keeps its folder unmarked for the files that follow",
    );
}

#[tokio::test]
async fn a_song_whose_album_was_deleted_while_it_waited_lands_nowhere() {
    let library = Library::new().await;
    let (_download, client) = download(&[1]);
    let turn = library.adoptions.turn().await;

    let landing = import(&library, client);
    let waited = waits(&landing).await;
    let _left_downloads = library
        .storage
        .albums()
        .delete_by_operator(library.album.id)
        .await
        .expect("the album is deleted");
    drop(turn);
    let landed = landing.await.expect("the import joins");

    assert_eq!(
        (true, true, Vec::<PathBuf>::new()),
        (waited, landed.is_err(), library.files_on_disk()),
        "no file is left in the library that no row records: {landed:?}",
    );
}

#[tokio::test]
async fn a_song_lands_on_its_track_as_the_turn_finds_it() {
    let library = Library::new().await;
    let (_download, client) = download(&[1, 2]);
    let turn = library.adoptions.turn().await;

    let landing = import(&library, client);
    let waited = waits(&landing).await;
    library.keep_lucky_alone_at_five().await;
    drop(turn);
    let landed = landing.await.expect("the import joins");

    assert_eq!(
        (true, true, vec![library.at(NEW_FOLDER, "05 - Lucky.flac")]),
        (
            waited,
            matches!(landed, Err(ImportError::InvalidReference { .. })),
            library.files_on_disk(),
        ),
        "Lucky lands under its new number, and Lull, whose track is gone, nowhere: {landed:?}",
    );
}

#[tokio::test]
async fn a_song_grabbed_alone_lands_on_its_track_as_the_turn_finds_it() {
    let library = Library::new().await;
    let (_download, client) = download(&[1, 2]);
    let hint = library.grabbed_alone(&[1, 2]).await;
    let turn = library.adoptions.turn().await;

    let landing = tokio::spawn({
        let library = Arc::clone(&library);
        async move {
            let (bus, _dispatch) = common::quiet_bus();
            MusicImportPipeline::new(&library.storage, &bus, &[], library.adoptions.clone())
                .on_item_download_complete(&client, HANDLE, &hint, Listings::StoredOnly, at(5_000))
                .await
        }
    });
    let waited = waits(&landing).await;
    library.keep_lucky_alone_at_five().await;
    drop(turn);
    let landed = landing.await.expect("the import joins");

    let lucky = library.at(NEW_FOLDER, "05 - Lucky.flac");
    let files = library.files_on_disk();
    let numbers: Vec<Option<u32>> = files.iter().map(|file| tagged_number(file)).collect();
    assert_eq!(
        (true, true, vec![lucky], vec![Some(5)]),
        (
            waited,
            matches!(landed, Err(ImportError::InvalidReference { .. })),
            files,
            numbers,
        ),
        "Lucky takes its new number in its name and its tag, and Lull, whose track is gone, \
         lands nowhere: {landed:?}",
    );
}

fn tagged_number(file: &Path) -> Option<u32> {
    lofty::read_from_path(file)
        .expect("the file reads")
        .primary_tag()
        .and_then(Accessor::track)
}
