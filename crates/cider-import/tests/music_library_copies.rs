// A library-scan unit's files judged against the copies the library holds on
// any album, and settled there, against a real `Storage` and real files.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{Album, QualityTier, ReleaseType};
use cider_import::music::{LibraryCopies, Listening, MusicImportOutcome, settle_library_copies};
use cider_import::settle::fingerprint::Program;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{NewTrack, Storage};
use cider_test_support::media_files::{self, AudioTags};
use lofty::config::WriteOptions;
use lofty::id3::v2::Id3v2Tag;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec,
};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const VARIOUS_ARTISTS_MB: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
const STEP_5_RG: &str = "5e0b9d1a-4c1f-4f3e-9a6b-1d2e3f4a5b65";
const SOULLUOS: &str = "785662b8-5557-4a48-96b2-9e9c0b749c0e";
const SOULLUOS_MS: u64 = 398_350;
const OTHER_RECORDING: &str = "11111111-2222-4333-8444-555555555555";
const ASKED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/fingerprint-asked.sh"
);

struct Library {
    root: TempDir,
    album: Album,
    track: i64,
    held: PathBuf,
}

async fn library(storage: &Storage) -> Library {
    let root = TempDir::new().expect("library root");
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Seeded,
            metadata: MetadataProfile::FirstListed,
            name: "Various Artists",
            sort_name: "Various Artists",
            mb_id: Some(VARIOUS_ARTISTS_MB),
        },
    )
    .await;
    let SeededAlbum { album, tracks } = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: "Ingredients, Step 5",
            mb_id: Some(STEP_5_RG),
            release_type: ReleaseType::Compilation,
            released_at: None,
            monitored: false,
            tracks: &[TrackSpec {
                disc: 1,
                number: 1,
                title: "Soulluos",
                length_ms: Some(398_000),
                recording: Some(SOULLUOS),
            }],
        },
    )
    .await;
    let track = tracks[0].id;
    let held = root
        .path()
        .join("Various Artists/Ingredients, Step 5/01 - Mystery School Ensemble - Soulluos.mp3");
    mp3(&held, SOULLUOS_MS + 400, 321, Some(SOULLUOS), 1);
    track_files::record(storage, track, &held, QualityTier::Mp3_320).await;
    Library {
        root,
        album,
        track,
        held,
    }
}

fn mp3(path: &Path, length_ms: u64, kbps: u32, recording: Option<&str>, content: u8) {
    let stream =
        media_files::mp3(Duration::from_millis(length_ms), kbps, content).expect("an MP3 stream");
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::Id3v2);
    tag.set_track(1);
    tag.set_title("Soulluos".to_owned());
    tag.set_artist("Mystery School Ensemble".to_owned());
    tag.set_album("Cookin' EP Volume 10".to_owned());
    tag.insert_text(ItemKey::AlbumArtist, "Various Artists".to_owned());
    let mut id3 = Id3v2Tag::from(tag);
    if let Some(recording) = recording {
        id3.insert_user_text("MusicBrainz Recording Id".to_owned(), recording.to_owned());
    }
    id3.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

fn flac(path: &Path, length_ms: u64, recording: &str, content: u8) {
    let stream =
        media_files::flac(Duration::from_millis(length_ms), 16, 44_100).expect("flac stream");
    media_files::write_tagged(
        path,
        &[stream, vec![content; 4_096]].concat(),
        TagType::VorbisComments,
        &AudioTags {
            track: Some(1),
            title: Some("Soulluos"),
            recording: Some(recording),
            ..AudioTags::default()
        },
    );
}

fn copy_in(library: &Library, name: &str) -> PathBuf {
    library
        .root
        .path()
        .join("Various Artists/Cookin' EP Volume 10")
        .join(name)
}

async fn reasons(storage: &Storage, album_id: i64) -> Vec<String> {
    track_files::settled_events(storage, album_id)
        .await
        .into_iter()
        .map(|(reason, _detail)| reason)
        .collect()
}

async fn recorded(storage: &Storage, track_id: i64) -> Vec<PathBuf> {
    track_files::recorded(storage, track_id)
        .await
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

#[tokio::test]
async fn a_worse_copy_is_deleted_and_recorded_on_the_album_holding_its_content() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let copy = copy_in(&library, "03. Mystery School Ensemble - Soullous.mp3");
    mp3(&copy, SOULLUOS_MS, 192, Some(SOULLUOS), 90);

    let settled = settle_library_copies(&storage, None, std::slice::from_ref(&copy), None, at(500))
        .await
        .expect("the settle");

    assert_eq!(
        (
            vec![copy.clone()],
            true,
            false,
            true,
            vec![library.held.clone()],
            vec!["removed_copy".to_owned()],
        ),
        (
            settled
                .iter()
                .map(|settled| settled.source.clone())
                .collect(),
            matches!(
                settled.first().map(|settled| &settled.outcome),
                Some(MusicImportOutcome::RemovedAsCopy { album_id, .. }) if *album_id == library.album.id
            ),
            copy.exists(),
            library.held.is_file(),
            recorded(&storage, library.track).await,
            reasons(&storage, library.album.id).await,
        ),
        "the 192 kbps copy goes, the compilation keeps its file and records the delete",
    );
}

#[tokio::test]
async fn a_better_copy_replaces_the_held_file_and_moves_into_its_albums_folder() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let copy = copy_in(&library, "03 Soulluos.flac");
    flac(&copy, SOULLUOS_MS, SOULLUOS, 91);

    let settled = settle_library_copies(&storage, None, std::slice::from_ref(&copy), None, at(500))
        .await
        .expect("the settle");

    let now_held = recorded(&storage, library.track).await;
    let events: BTreeSet<String> = reasons(&storage, library.album.id)
        .await
        .into_iter()
        .collect();
    assert_eq!(
        (
            true,
            false,
            false,
            1,
            true,
            BTreeSet::from(["moved".to_owned(), "replaced".to_owned()]),
        ),
        (
            matches!(
                settled.first().map(|settled| &settled.outcome),
                Some(MusicImportOutcome::Replaced { .. })
            ),
            copy.exists(),
            library.held.exists(),
            now_held.len(),
            now_held
                .iter()
                .all(|path| { path.parent() == library.held.parent() && path.is_file() }),
            events,
        ),
        "the FLAC replaces the compilation's MP3, moving into its folder",
    );
}

#[tokio::test]
async fn a_copy_another_title_records_is_never_deleted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let copy = copy_in(&library, "03. Mystery School Ensemble - Soullous.mp3");
    mp3(&copy, SOULLUOS_MS, 192, Some(SOULLUOS), 90);
    let other = storage
        .tracks()
        .create(&NewTrack {
            album_id: library.album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 9,
            title: "Bonus".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track")
        .id;

    assert!(
        LibraryCopies::read(&storage, None, std::slice::from_ref(&copy), None)
            .await
            .expect("the judgement")
            .hold_every_file(),
        "unrecorded, the file is a copy of the compilation's",
    );
    track_files::record(&storage, other, &copy, QualityTier::Mp3_V0).await;
    let settled = settle_library_copies(&storage, None, std::slice::from_ref(&copy), None, at(500))
        .await
        .expect("the settle");

    assert_eq!(
        (false, true, Vec::<String>::new()),
        (
            settled
                .iter()
                .any(|settled| matches!(settled.outcome, MusicImportOutcome::RemovedAsCopy { .. })),
            copy.is_file(),
            reasons(&storage, library.album.id).await,
        ),
        "a file a row records stays, though the judge reads it as a copy",
    );
}

#[tokio::test]
async fn a_various_artists_track_takes_a_copy_by_its_recording_id_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let untagged = copy_in(&library, "01 Soulluos.mp3");
    mp3(&untagged, SOULLUOS_MS, 192, None, 92);
    let tagged = copy_in(&library, "03 Soulluos.mp3");
    mp3(&tagged, SOULLUOS_MS, 192, Some(SOULLUOS), 92);

    let mut held = Vec::new();
    for file in [&untagged, &tagged] {
        held.push(
            LibraryCopies::read(
                &storage,
                Some(&library.album),
                std::slice::from_ref(file),
                None,
            )
            .await
            .expect("the judgement")
            .hold_every_file(),
        );
    }

    assert_eq!(
        vec![false, true],
        held,
        "a file whose number and title name the compilation's track is no copy of it without \
         the track's recording id",
    );
}

#[tokio::test]
async fn nothing_is_a_copy_of_a_held_file_gone_from_disk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let copy = copy_in(&library, "03. Mystery School Ensemble - Soullous.mp3");
    mp3(&copy, SOULLUOS_MS, 192, Some(SOULLUOS), 90);
    std::fs::remove_file(&library.held).expect("remove the held file");

    let settled = settle_library_copies(&storage, None, std::slice::from_ref(&copy), None, at(500))
        .await
        .expect("the settle");

    assert_eq!(
        (true, true),
        (settled.is_empty(), copy.is_file()),
        "the only copy left of the content stays",
    );
}

#[tokio::test]
async fn identical_audio_with_no_recording_id_counts_only_against_the_adopted_albums_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    // The held file's very audio frames, its tags lacking only the recording id.
    let copy = copy_in(&library, "01 Soulluos.mp3");
    mp3(&copy, SOULLUOS_MS + 400, 321, None, 1);

    let in_review =
        settle_library_copies(&storage, None, std::slice::from_ref(&copy), None, at(500))
            .await
            .expect("the review folder's settle")
            .len();
    let stood = copy.exists();
    let in_adopt = settle_library_copies(
        &storage,
        Some(&library.album),
        std::slice::from_ref(&copy),
        None,
        at(500),
    )
    .await
    .expect("the adopt's settle")
    .len();

    assert_eq!(
        ((0, true), (1, false), true),
        (
            (in_review, stood),
            (in_adopt, copy.exists()),
            library.held.is_file()
        ),
        "a review folder reaches held tracks by its files' recording ids alone, so a copy \
         naming none stays; beside the album it is adopted onto, its identical audio makes it \
         that album's copy",
    );
}

#[tokio::test]
async fn a_namesake_of_another_recording_id_is_never_fingerprinted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let program = Program::new(PathBuf::from(ASKED));
    let artists = [library.album.artist_id];
    let listening = Listening {
        program: &program,
        artists: &artists,
    };
    let asked = |file: &Path| PathBuf::from(format!("{}.asked", file.display())).exists();
    let other = copy_in(&library, "01 Soulluos.mp3");
    mp3(&other, SOULLUOS_MS, 320, Some(OTHER_RECORDING), 90);

    LibraryCopies::read(
        &storage,
        None,
        std::slice::from_ref(&other),
        Some(listening),
    )
    .await
    .expect("the judgement");
    let before = (asked(&other), asked(&library.held));
    let untagged = library
        .root
        .path()
        .join("Various Artists/Untagged/01 Soulluos.mp3");
    mp3(&untagged, SOULLUOS_MS, 320, None, 91);
    LibraryCopies::read(
        &storage,
        None,
        std::slice::from_ref(&untagged),
        Some(listening),
    )
    .await
    .expect("the judgement");

    assert_eq!(
        ((false, false), (true, true)),
        (before, (asked(&untagged), asked(&library.held))),
        "a copy of another recording id is never fingerprinted against its namesake; one \
         naming no recording is",
    );
}

#[tokio::test]
async fn identical_audio_of_a_namesake_counts_with_no_fingerprint() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = library(&storage).await;
    let program = Program::new(PathBuf::from(ASKED));
    let artists = [library.album.artist_id];
    let copy = copy_in(&library, "01 Soulluos.mp3");
    mp3(&copy, SOULLUOS_MS + 400, 321, None, 1);

    let settled = settle_library_copies(
        &storage,
        None,
        std::slice::from_ref(&copy),
        Some(Listening {
            program: &program,
            artists: &artists,
        }),
        at(500),
    )
    .await
    .expect("the review folder's settle")
    .len();

    let asked = PathBuf::from(format!("{}.asked", copy.display())).exists();
    assert_eq!(
        (1, false, false, true),
        (settled, copy.exists(), asked, library.held.is_file()),
        "a namesake whose held file carries the copy's audio payload takes it as a copy with \
         no fingerprint taken",
    );
}
