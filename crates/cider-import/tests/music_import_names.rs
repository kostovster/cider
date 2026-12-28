// The names an album download takes as it lands, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{Album, MediaType, QualityTier, ReleaseType, VARIOUS_ARTISTS_MBID};
use cider_import::AdoptionLock;
use cider_import::music::{
    AlbumMatchHint, FileMapping, Listings, MappedOutcome, MusicImportOutcome, MusicImportPipeline,
};
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{LibrarySettingsUpdate, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::hard_link::is_hard_link_of;
use cider_test_support::media_files::{self, AudioTags};
use lofty::file::TaggedFileExt as _;
use lofty::prelude::{Accessor as _, ItemKey};
use lofty::tag::TagType;
use tempfile::TempDir;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const LENGTH: Duration = Duration::from_secs(200);
const HANDLE: &str = "hash-names";
const TITLES: [&str; 3] = ["Airbag", "Lucky", "Lull"];

struct Library {
    storage: Storage,
    root: TempDir,
    download: TempDir,
    album: Album,
    tracks: Vec<i64>,
    _db: TempDir,
}

impl Library {
    // An album by the artist of `artist_mb` holding no song, names in songs switched `on` or off.
    async fn new(artist: &str, artist_mb: &str, on: bool) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let (root, download) = (
            TempDir::new().expect("library root"),
            TempDir::new().expect("download folder"),
        );
        let artist_id = music::seed_artist(
            &storage,
            ArtistSpec {
                root: root.path(),
                profile: Profile::Own(quality_profile(
                    "Any",
                    MediaType::Music,
                    &[
                        QualityTier::Flac,
                        QualityTier::Mp3_320,
                        QualityTier::AudioOther,
                    ],
                    QualityTier::Flac,
                )),
                metadata: MetadataProfile::FirstListed,
                name: artist,
                sort_name: artist,
                mb_id: Some(artist_mb),
            },
        )
        .await;
        let tracks: Vec<TrackSpec<'_>> = (1..)
            .zip(TITLES)
            .map(|(number, title)| TrackSpec {
                disc: 1,
                number,
                title,
                length_ms: i64::try_from(LENGTH.as_millis()).ok(),
                recording: None,
            })
            .collect();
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
        storage
            .library_settings()
            .put(
                &LibrarySettingsUpdate {
                    tidy_music_folders: false,
                    tag_music_files: on,
                },
                5,
            )
            .await
            .expect("the switch");
        Self {
            storage,
            root,
            download,
            album: seeded.album,
            tracks: seeded.tracks.iter().map(|track| track.id).collect(),
            _db: dir,
        }
    }

    async fn radiohead(on: bool) -> Self {
        Self::new("Radiohead", ARTIST_MB, on).await
    }

    fn brought(&self, name: &str) -> PathBuf {
        self.download.path().join(name)
    }

    fn brings_flac(&self, name: &str, track: u32) -> PathBuf {
        let path = self.brought(name);
        let mut stream = media_files::flac(LENGTH, 16, 44_100).expect("a FLAC stream");
        stream.extend_from_slice(b"\xFF\xF8 frames of a song");
        media_files::write_tagged(&path, &stream, TagType::VorbisComments, &rip(track));
        path
    }

    async fn import(&self, now: i64) -> Vec<MusicImportOutcome> {
        let client = FakeDownloadClient::completed(
            HANDLE,
            "OK Computer",
            self.download.path().to_path_buf(),
        );
        let (bus, _dispatch) = common::quiet_bus();
        MusicImportPipeline::new(&self.storage, &bus, &[], AdoptionLock::default())
            .on_download_complete(
                &client,
                HANDLE,
                &AlbumMatchHint {
                    album_id: Some(self.album.id),
                    grab_id: None,
                },
                Listings::StoredOnly,
                at(now),
            )
            .await
            .expect("the import runs")
    }

    async fn landed(&self, track: usize) -> PathBuf {
        let recorded = track_files::recorded(&self.storage, self.tracks[track]).await;
        let [only] = recorded.as_slice() else {
            panic!("track {track} holds {recorded:?}");
        };
        assert!(
            Path::new(only).starts_with(self.root.path()),
            "{only} lies in the library",
        );
        PathBuf::from(only)
    }
}

fn rip(track: u32) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        title: usize::try_from(track - 1)
            .ok()
            .and_then(|index| TITLES.get(index))
            .copied(),
        artist: Some("Thom Yorke"),
        album: Some("ok computer rip"),
        ..AudioTags::default()
    }
}

// (album, album artist, artist) as a player reads them.
fn names(path: &Path) -> [Option<String>; 3] {
    let tagged = lofty::read_from_path(path).expect("the song reads");
    let tag = tagged.primary_tag().expect("a tag");
    [
        tag.album().map(std::borrow::Cow::into_owned),
        tag.get_string(ItemKey::AlbumArtist).map(str::to_owned),
        tag.artist().map(std::borrow::Cow::into_owned),
    ]
}

fn cider_s(album_artist: &str) -> [Option<String>; 3] {
    ["OK Computer", album_artist, "Thom Yorke"].map(|name| Some(name.to_owned()))
}

fn words(outcomes: &[MusicImportOutcome]) -> Vec<&'static str> {
    outcomes
        .iter()
        .map(|outcome| match outcome {
            MusicImportOutcome::Imported { .. } => "imported",
            MusicImportOutcome::SkippedIdentical { .. } => "already landed",
            MusicImportOutcome::ContestedSlot { .. } => "contested",
            MusicImportOutcome::Conflict { .. } => "conflict",
            _ => "other",
        })
        .collect()
}

#[tokio::test]
async fn songs_land_with_cider_s_names_and_the_download_keeps_its_bytes() {
    let library = Library::radiohead(true).await;
    let flac = library.brings_flac("01 Airbag.flac", 1);
    let mp3 = library.brought("02 Lucky.mp3");
    let stream = media_files::mp3(LENGTH, 320, 0).expect("an MP3 stream");
    media_files::write_tagged(&mp3, &stream, TagType::Id3v2, &rip(2));
    let wave = library.brought("03 Lull.wav");
    std::fs::write(
        &wave,
        media_files::wav(100, 1, &vec![0.0; 20_000]).expect("a wave"),
    )
    .expect("a song of a format cider does not write");
    let brought = [&flac, &mp3, &wave].map(|path| std::fs::read(path).expect("bytes"));

    let first = library.import(5_000).await;
    let again = library.import(5_100).await;

    let landed = [
        library.landed(0).await,
        library.landed(1).await,
        library.landed(2).await,
    ];
    assert_eq!(
        (
            vec!["imported"; 3],
            vec!["already landed"; 3],
            [cider_s("Radiohead"), cider_s("Radiohead")],
            [false, false, true],
            brought,
        ),
        (
            words(&first),
            words(&again),
            [names(&landed[0]), names(&landed[1])],
            [
                is_hard_link_of(&flac, &landed[0]),
                is_hard_link_of(&mp3, &landed[1]),
                is_hard_link_of(&wave, &landed[2]),
            ],
            [&flac, &mp3, &wave].map(|path| std::fs::read(path).expect("bytes")),
        ),
    );
}

#[tokio::test]
async fn songs_land_as_they_came_while_the_switch_is_off() {
    let library = Library::radiohead(false).await;
    let flac = library.brings_flac("01 Airbag.flac", 1);

    let outcomes = library.import(5_000).await;

    assert_eq!(
        (vec!["imported"], true),
        (
            words(&outcomes),
            is_hard_link_of(&flac, &library.landed(0).await)
        ),
    );
}

#[tokio::test]
async fn a_song_placed_by_a_pass_that_stopped_before_its_record_is_taken_over() {
    let library = Library::radiohead(true).await;
    library.brings_flac("01 Airbag.flac", 1);
    library.import(5_000).await;
    let placed = library.landed(0).await;
    sqlx::query("DELETE FROM track_files")
        .execute(library.storage.pool().write())
        .await
        .expect("the row never came");

    let outcomes = library.import(6_000).await;

    assert_eq!(
        (vec!["imported"], placed, cider_s("Radiohead")),
        (
            words(&outcomes),
            library.landed(0).await,
            names(&library.landed(0).await)
        ),
        "the song at the name is this download's, whatever names it carries",
    );
}

#[tokio::test]
async fn one_song_brought_twice_lands_once_and_is_no_conflict() {
    let library = Library::radiohead(true).await;
    let first = library.brings_flac("01 Airbag.flac", 1);
    std::fs::copy(&first, library.brought("01 Airbag (1).flac")).expect("its double");

    let outcomes = library.import(5_000).await;

    assert_eq!(
        (vec!["imported", "contested"], cider_s("Radiohead")),
        (words(&outcomes), names(&library.landed(0).await)),
    );
}

#[tokio::test]
async fn a_compilation_s_song_keeps_its_own_artist() {
    let library = Library::new("Various Artists", VARIOUS_ARTISTS_MBID, true).await;
    library.brings_flac("01 Airbag.flac", 1);

    library.import(5_000).await;

    assert_eq!(cider_s("Various Artists"), names(&library.landed(0).await),);
}

#[tokio::test]
async fn a_song_that_cannot_take_the_names_lands_as_it_came() {
    let library = Library::radiohead(true).await;
    let odd = library.brings_flac("01 Airbag.flac", 1);
    let mut bytes = std::fs::read(&odd).expect("bytes");
    // More metadata blocks than cider walks, so it does not write them.
    bytes.splice(42..42, [1_u8, 0, 0, 0].repeat(1_100));
    std::fs::write(&odd, bytes).expect("the odd song");

    let outcomes = library.import(5_000).await;

    assert_eq!(
        (vec!["imported"], true),
        (
            words(&outcomes),
            is_hard_link_of(&odd, &library.landed(0).await)
        ),
    );
}

#[tokio::test]
async fn a_song_imported_by_hand_lands_with_the_names_too() {
    let library = Library::radiohead(true).await;
    let release = library.brought("release");
    std::fs::create_dir(&release).expect("the release's folder");
    let flac = library.brings_flac("release/01 Airbag.flac", 1);
    let client = FakeDownloadClient::completed(HANDLE, "OK Computer", release);
    client.set_default_save_path(library.download.path().to_path_buf());
    let (bus, _dispatch) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&library.storage, &bus, &[], AdoptionLock::default());
    let listed = pipeline
        .download_files(&client, HANDLE, library.album.id)
        .await
        .expect("the download lists its file");

    let imported = pipeline
        .import_mapped(
            &client,
            HANDLE,
            library.album.id,
            None,
            &[FileMapping {
                index: listed[0].index,
                token: listed[0].token.clone(),
                track_id: library.tracks[0],
            }],
            at(5_000),
        )
        .await
        .expect("the import runs");

    let landed = library.landed(0).await;
    assert_eq!(
        (vec![MappedOutcome::Imported], cider_s("Radiohead"), false),
        (
            imported.files.iter().map(|file| file.outcome).collect(),
            names(&landed),
            is_hard_link_of(&flac, &landed),
        ),
    );
}

#[tokio::test]
async fn a_song_under_another_format_s_name_is_judged_by_what_it_is_as_it_lands() {
    let library = Library::radiohead(true).await;
    let flac = library.brings_flac("Airbag.flac", 2);
    std::fs::rename(&flac, library.brought("01.mp3")).expect("the wrong ending");

    let outcomes = library.import(5_000).await;

    let tagged = lofty::probe::Probe::open(library.landed(0).await)
        .expect("the song opens")
        .guess_file_type()
        .expect("its type")
        .read()
        .expect("the song reads");
    assert_eq!(
        (vec!["imported"], Some("OK Computer"), Some("2")),
        (
            words(&outcomes),
            tagged
                .primary_tag()
                .and_then(|tag| tag.get_string(ItemKey::AlbumTitle)),
            tagged
                .primary_tag()
                .and_then(|tag| tag.get_string(ItemKey::TrackNumber)),
        ),
        "a song that names another one keeps its own number",
    );
}
