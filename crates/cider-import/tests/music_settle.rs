// The settle of duplicate copies in the library-scan adopt, the album rescan and the download import, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use cider_core::{
    Album, MediaType, QualityProfile, QualityTier, ReleaseType, TrackHistoryKind, TrackMetadata,
};
use cider_import::music::tagging::{Run, Step};
use cider_import::music::{AlbumMatchHint, Listings, MusicImportOutcome, MusicImportPipeline};
use cider_import::{AdoptionLock, AlbumRescanSummary, ImportError};
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{LibrarySettingsUpdate, NewAlbum, NewTrack, Storage};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeDownloadClient, FakeMusicMetadataProvider};
use lofty::config::WriteOptions;
use lofty::file::{AudioFile as _, TaggedFileExt as _};
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const STEREO: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
const MONO: &str = "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d";
const LENGTH_MS: u64 = 200_000;
const DOWNLOAD: &str = "hash-settle";

struct Library {
    root: TempDir,
    album: Album,
    tracks: Vec<i64>,
}

impl Library {
    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    // The album's own folder, as a scan adopts it: no year suffix.
    fn home(&self, name: &str) -> PathBuf {
        self.path(&format!("Radiohead/OK Computer/{name}"))
    }
}

// An album of `titles` at tracks 1..; its artist ranks FLAC above MP3.
async fn library(storage: &Storage, titles: &[&str]) -> Library {
    library_in(storage, titles, TempDir::new().expect("library root")).await
}

async fn library_in(storage: &Storage, titles: &[&str], root: TempDir) -> Library {
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Own(QualityProfile {
                upgrade_allowed: false,
                ..quality_profile(
                    "Any",
                    MediaType::Music,
                    &[QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
                    QualityTier::Flac,
                )
            }),
            metadata: MetadataProfile::FirstListed,
            name: "Radiohead",
            sort_name: "Radiohead",
            mb_id: Some(ARTIST_MB),
        },
    )
    .await;
    let tracks: Vec<TrackSpec<'_>> = (1..)
        .zip(titles)
        .map(|(number, title)| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
            recording: (number == 1).then_some(STEREO),
        })
        .collect();
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: "OK Computer",
            mb_id: Some(ALBUM_RG),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
            tracks: &tracks,
        },
    )
    .await;
    Library {
        root,
        album: seeded.album,
        tracks: seeded.tracks.iter().map(|track| track.id).collect(),
    }
}

#[derive(Clone, Copy)]
struct Fixture {
    track: Option<u32>,
    title: Option<&'static str>,
    album: &'static str,
    length_ms: Option<u64>,
    recording: Option<&'static str>,
}

fn fixture(track: u32, title: &'static str) -> Fixture {
    Fixture {
        track: Some(track),
        title: Some(title),
        album: "OK Computer",
        length_ms: Some(LENGTH_MS),
        recording: None,
    }
}

fn write(path: &Path, bytes: &[u8], tag_type: TagType, fixture: Fixture) {
    media_files::write_tagged(
        path,
        bytes,
        tag_type,
        &AudioTags {
            track: fixture.track,
            title: fixture.title,
            album: Some(fixture.album),
            album_artist: Some("Radiohead"),
            release_group: matches!(tag_type, TagType::VorbisComments).then_some(ALBUM_RG),
            recording: fixture.recording,
            ..AudioTags::default()
        },
    );
}

fn flac(path: &Path, fixture: Fixture) {
    let stream = fixture.length_ms.map_or_else(media_files::bare_flac, |ms| {
        media_files::flac(Duration::from_millis(ms), 16, 44_100).expect("a FLAC stream")
    });
    write(path, &stream, TagType::VorbisComments, fixture);
}

fn mp3(path: &Path, fixture: Fixture) {
    write(path, &media_files::bare_mp3(), TagType::Id3v2, fixture);
}

async fn adopt(storage: &Storage, album: &Album, files: &[PathBuf]) {
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(album, files, at(5_000))
        .await
        .expect("adopt in place");
}

fn flac_with_format(path: &Path, bits: u8, rate: u32, comment: Option<&str>) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    let stream =
        media_files::flac(Duration::from_millis(LENGTH_MS), bits, rate).expect("a FLAC stream");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(1);
    tag.set_title("Airbag".to_owned());
    tag.set_album("OK Computer".to_owned());
    tag.insert_text(ItemKey::AlbumArtist, "Radiohead".to_owned());
    tag.insert_text(ItemKey::MusicBrainzReleaseGroupId, ALBUM_RG.to_owned());
    if let Some(comment) = comment {
        tag.insert_text(ItemKey::Comment, comment.to_owned());
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

// The PCM stream is as long as the MP3 fixture.
fn wav(path: &Path, fixture: Fixture) {
    write(path, &common::wav_bytes(), TagType::Id3v2, fixture);
}

async fn rescan(storage: &Storage, album: &Album) -> AlbumRescanSummary {
    cider_import::rescan_album(storage, album.id, at(6_000))
        .await
        .expect("rescan")
}

// The album's first two tracks held in its folder, and its third in `elsewhere`.
async fn held_in_two_folders(storage: &Storage, library: &Library, elsewhere: &Path) -> PathBuf {
    for (index, title) in [(0, "Airbag"), (1, "Paranoid Android")] {
        let number = u32::try_from(index + 1).expect("fits");
        let kept = library.home(&format!("0{number} - {title}.flac"));
        flac(&kept, fixture(number, title));
        track_files::record(storage, library.tracks[index], &kept, QualityTier::Flac).await;
    }
    let outside = elsewhere.join("03 Lull.flac");
    flac(&outside, fixture(3, "Lull"));
    track_files::record(storage, library.tracks[2], &outside, QualityTier::Flac).await;
    outside
}

fn parent_of(path: &str) -> Option<PathBuf> {
    Path::new(path).parent().map(|parent| parent.join(""))
}

#[tokio::test]
async fn a_second_copy_of_an_adopted_album_is_removed_with_its_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let folder = library.path("Radiohead/OK Computer (1997)");
    let copy = folder.join("01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (
            (false, false, true),
            vec![kept.display().to_string()],
            vec![(
                "removed_copy".to_owned(),
                track_files::detail(&[("from", &copy), ("kept", &kept)])
            )],
        ),
        (
            (copy.exists(), folder.exists(), kept.exists()),
            track_files::recorded(&storage, library.tracks[0]).await,
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the copy and its emptied folder go, the track keeps its file, and the delete is \
         recorded on the album",
    );
}

#[tokio::test]
async fn a_lossless_copy_replaces_the_recorded_mp3_and_moves_into_the_album_folder_retagged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let folder = library.path("Radiohead/OK Computer [FLAC]");
    let lossless = folder.join("01 Airbag.flac");
    flac(
        &lossless,
        Fixture {
            album: "OK Computer (Remastered)",
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    let tags = lofty::read_from_path(&landed).expect("the placed copy reads");
    let tag = tags.primary_tag().expect("the placed copy is tagged");
    let upgraded = storage
        .track_history()
        .by_track(library.tracks[0])
        .await
        .expect("history")
        .into_iter()
        .any(|row| row.kind == TrackHistoryKind::Upgraded);
    assert_eq!(
        (
            1,
            Some(library.home("")),
            (false, false, false, true),
            Some("OK Computer".to_owned()),
            true,
            vec![
                (
                    "moved".to_owned(),
                    track_files::detail(&[("from", &lossless), ("to", &landed)])
                ),
                (
                    "replaced".to_owned(),
                    track_files::detail(&[("from", &held), ("kept", &landed)])
                ),
            ],
        ),
        (
            rows.len(),
            landed.parent().map(|parent| parent.join("")),
            (
                held.exists(),
                lossless.exists(),
                folder.exists(),
                landed.exists()
            ),
            tag.album().map(std::borrow::Cow::into_owned),
            upgraded,
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the FLAC moves into the album's folder under the scheme's name with the album's \
         tags, takes the track, and the MP3 and the emptied folder go",
    );
}

#[tokio::test]
async fn a_copy_of_another_length_stays_unrecorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let other = library.path("Radiohead/OK Computer (Live)/01 Airbag.flac");
    flac(
        &other,
        Fixture {
            length_ms: Some(LENGTH_MS + 10_000),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&other)).await;

    assert_eq!(
        (true, vec![kept.display().to_string()], Vec::new()),
        (
            other.exists(),
            track_files::recorded(&storage, library.tracks[0]).await,
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "a copy 10 s longer is another version: it stays on disk and unrecorded",
    );
}

#[tokio::test]
async fn same_length_twins_keep_one_and_remove_the_other() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let first = library.home("01 Airbag.flac");
    let second = library.home("Airbag.flac");
    flac(&first, fixture(1, "Airbag"));
    flac(&second, fixture(1, "Airbag"));

    adopt(&storage, &library.album, &[first.clone(), second.clone()]).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    assert_eq!(
        (1, 1, true),
        (
            rows.len(),
            [&first, &second]
                .iter()
                .filter(|path| path.exists())
                .count(),
            rows.first().is_some_and(|row| Path::new(row).exists()),
        ),
        "one twin takes the track where it lies and the other is deleted",
    );
}

#[tokio::test]
async fn a_deluxe_folder_adds_its_bonus_tracks_into_the_album_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android", "Lull"]).await;
    for (track, title, name) in [
        (1, "Airbag", "01 - Airbag.flac"),
        (2, "Paranoid Android", "02 - Paranoid Android.flac"),
    ] {
        let kept = library.home(name);
        flac(&kept, fixture(track, title));
        track_files::record(
            &storage,
            library.tracks[usize::try_from(track - 1).expect("fits")],
            &kept,
            QualityTier::Flac,
        )
        .await;
    }
    let deluxe = library.path("Radiohead/OK Computer (Deluxe)");
    let files: Vec<PathBuf> = [(1, "Airbag"), (2, "Paranoid Android"), (3, "Lull")]
        .into_iter()
        .map(|(track, title)| {
            let path = deluxe.join(format!("0{track} {title}.flac"));
            flac(&path, fixture(track, title));
            path
        })
        .collect();

    adopt(&storage, &library.album, &files).await;

    let bonus = track_files::recorded(&storage, library.tracks[2]).await;
    assert_eq!(
        (
            1,
            Some(library.home("")),
            false,
            vec![library.home("01 - Airbag.flac").display().to_string()],
        ),
        (
            bonus.len(),
            bonus
                .first()
                .and_then(|path| Path::new(path).parent().map(|parent| parent.join(""))),
            deluxe.exists(),
            track_files::recorded(&storage, library.tracks[0]).await,
        ),
        "the bonus track moves into the album's folder, the copies of the held tracks go, \
         and so does the emptied deluxe folder",
    );
}

#[tokio::test]
async fn a_copy_hardlinked_to_a_download_is_removed_by_name_and_the_download_keeps_its_bytes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let downloads = TempDir::new().expect("downloads");
    let seeding = downloads.path().join("01 Airbag.flac");
    flac(&seeding, fixture(1, "Airbag"));
    let bytes = std::fs::read(&seeding).expect("the download reads");
    let copy = library.path("Radiohead/OK Computer (1997)/01 Airbag.flac");
    std::fs::create_dir_all(copy.parent().expect("a folder")).expect("mkdir");
    std::fs::hard_link(&seeding, &copy).expect("the copy links the download");

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (false, bytes),
        (
            copy.exists(),
            std::fs::read(&seeding).expect("the download reads")
        ),
        "the library name goes and the seeding download keeps its bytes",
    );
}

#[tokio::test]
async fn a_copy_another_album_records_is_never_removed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let other_album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: library.album.artist_id,
            mb_id: None,
            title: "Airbag / How Am I Driving?".to_owned(),
            release_type: ReleaseType::Ep,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("another album");
    let other_track = storage
        .tracks()
        .create(&NewTrack {
            album_id: other_album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("its track");
    let copy = library.path("Radiohead/Airbag EP/01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));
    track_files::record(&storage, other_track.id, &copy, QualityTier::Flac).await;

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (true, vec![copy.display().to_string()]),
        (
            copy.exists(),
            track_files::recorded(&storage, other_track.id).await
        ),
        "a file another album records stays on disk and on that album",
    );
}

#[tokio::test]
async fn a_copy_is_kept_when_the_kept_file_is_gone_from_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    std::fs::remove_file(&kept).expect("the kept file goes outside cider");
    let copy = library.path("Radiohead/OK Computer (1997)/01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    assert!(
        copy.exists(),
        "the copy is the only one left on disk and stays"
    );
}

#[tokio::test]
async fn an_instrumental_claiming_a_held_vocal_slot_is_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Intro", "Brother", "Rise", "Living The Dream"]).await;
    let vocal = library.home("04 - Living The Dream.flac");
    flac(
        &vocal,
        Fixture {
            length_ms: Some(227_290),
            ..fixture(4, "Living The Dream")
        },
    );
    track_files::record(&storage, library.tracks[3], &vocal, QualityTier::Flac).await;
    let instrumental =
        library.path("Radiohead/Living The Dream/Living The Dream (Instrumental).flac");
    flac(
        &instrumental,
        Fixture {
            title: None,
            length_ms: Some(227_160),
            ..fixture(4, "Living The Dream")
        },
    );

    adopt(
        &storage,
        &library.album,
        std::slice::from_ref(&instrumental),
    )
    .await;

    assert_eq!(
        (true, vec![vocal.display().to_string()]),
        (
            instrumental.exists(),
            track_files::recorded(&storage, library.tracks[3]).await
        ),
        "an untitled file numbered to the vocal's slot 0.13 s from it claims it loosely, \
         so it is never judged the same content",
    );
}

#[tokio::test]
async fn mono_and_stereo_twins_are_both_kept() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Song"]).await;
    let stereo = library.home("01 Song.flac");
    let mono = library.home("01 Song (mono).flac");
    flac(
        &stereo,
        Fixture {
            recording: Some(STEREO),
            ..fixture(1, "Song")
        },
    );
    flac(
        &mono,
        Fixture {
            recording: Some(MONO),
            ..fixture(1, "Song")
        },
    );

    adopt(&storage, &library.album, &[stereo.clone(), mono.clone()]).await;

    assert_eq!(
        (true, true, Vec::<String>::new()),
        (
            stereo.exists(),
            mono.exists(),
            track_files::recorded(&storage, library.tracks[0]).await
        ),
        "two recordings of one title are two versions: both stay and neither is picked",
    );
}

#[tokio::test]
async fn a_held_file_on_a_loose_claim_is_never_replaced() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag (Remastered).mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag (Remastered)")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let lossless = library.path("Radiohead/OK Computer [FLAC]/01 Airbag.flac");
    flac(
        &lossless,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    assert_eq!(
        (true, true, vec![held.display().to_string()]),
        (
            held.exists(),
            lossless.exists(),
            track_files::recorded(&storage, library.tracks[0]).await
        ),
        "a held file whose title agreed only once decorated proves no same content",
    );
}

#[tokio::test]
async fn a_rescan_removes_a_copy_of_a_kept_file_in_the_albums_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let copy = library.home("01 Airbag (1).flac");
    flac(&copy, fixture(1, "Airbag"));

    let summary = cider_import::rescan_album(&storage, library.album.id, at(6_000))
        .await
        .expect("rescan");

    assert_eq!(
        ((0, 0, 1), false, vec![kept.display().to_string()]),
        (
            (summary.added, summary.ignored, summary.removed),
            copy.exists(),
            track_files::recorded(&storage, library.tracks[0]).await,
        ),
        "the rescan deletes the copy and the track keeps its file",
    );
}

#[tokio::test]
async fn a_better_copy_renamed_over_the_replaced_file_records_its_own_size() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.flac");
    flac_with_format(&held, 16, 44_100, None);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    let better = library.path("Radiohead/OK Computer [24-96]/01 Airbag.flac");
    flac_with_format(&better, 24, 96_000, Some(&"x".repeat(4_000)));

    adopt(&storage, &library.album, std::slice::from_ref(&better)).await;

    let rows = storage
        .track_files()
        .by_track(library.tracks[0])
        .await
        .expect("files");
    let row = rows.first().expect("the track holds a file");
    let on_disk = std::fs::metadata(&row.path)
        .expect("the recorded file stats")
        .len();
    assert_eq!(
        (held.display().to_string(), false, on_disk),
        (row.path.clone(), better.exists(), row.size_bytes),
        "the better copy takes the replaced file's name, and its row records the size of \
         the file now at that path",
    );
}

#[tokio::test]
async fn a_wav_copy_better_than_the_recorded_mp3_replaces_it_and_moves_untagged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let folder = library.path("Radiohead/OK Computer [WAV]");
    let lossless = folder.join("01 Airbag.wav");
    wav(&lossless, fixture(1, "Airbag"));
    let bytes = std::fs::read(&lossless).expect("the copy reads");

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let landed = rows.first().map(PathBuf::from);
    assert_eq!(
        (
            1,
            Some(library.home("01 - Airbag.wav")),
            Some(bytes),
            (false, false, false),
        ),
        (
            rows.len(),
            landed.clone(),
            landed.and_then(|landed| std::fs::read(landed).ok()),
            (held.exists(), lossless.exists(), folder.exists()),
        ),
        "the WAV takes the track under the scheme's name in the album's folder with its \
         bytes as they were, and the MP3 and the emptied folder go",
    );
}

#[tokio::test]
async fn a_landing_wav_file_moves_into_the_album_folder_with_its_bytes_unchanged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let folder = library.path("Radiohead/OK Computer (1997)");
    let copy = folder.join("01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));
    let landing = folder.join("02 Paranoid Android.wav");
    wav(&landing, fixture(2, "Paranoid Android"));
    let bytes = std::fs::read(&landing).expect("the file reads");

    adopt(&storage, &library.album, &[copy.clone(), landing.clone()]).await;

    let rows = track_files::recorded(&storage, library.tracks[1]).await;
    let landed = rows.first().map(PathBuf::from);
    assert_eq!(
        (
            vec![
                library
                    .home("02 - Paranoid Android.wav")
                    .display()
                    .to_string()
            ],
            Some(bytes),
            (false, false),
        ),
        (
            rows,
            landed.and_then(|landed| std::fs::read(landed).ok()),
            (copy.exists(), folder.exists()),
        ),
        "the WAV moves into the album's folder under the scheme's name, its bytes \
         untouched, beside the deleted copy",
    );
}

#[tokio::test]
async fn landing_files_stay_put_when_every_settle_delete_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let outside = TempDir::new().expect("a folder outside the library");
    let copy = outside.path().join("01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));
    let landing = library.path("Radiohead/OK Computer (1997)/02 Paranoid Android.flac");
    flac(&landing, fixture(2, "Paranoid Android"));

    adopt(&storage, &library.album, &[copy.clone(), landing.clone()]).await;

    assert_eq!(
        (true, vec![landing.display().to_string()]),
        (
            copy.exists(),
            track_files::recorded(&storage, library.tracks[1]).await
        ),
        "a copy the roots do not hold stays, so the unit deleted nothing and its landing \
         file is recorded where it lies",
    );
}

#[tokio::test]
async fn a_rescan_that_settles_a_copy_moves_the_bonus_track_into_the_album_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(
        &storage,
        &["Airbag", "Paranoid Android", "Lull", "Climbing"],
    )
    .await;
    let elsewhere = library.path("Radiohead/OK Computer (Bonus)");
    held_in_two_folders(&storage, &library, &elsewhere).await;
    let copy = elsewhere.join("01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));
    let bonus = elsewhere.join("04 Climbing.flac");
    flac(&bonus, fixture(4, "Climbing"));

    let summary = rescan(&storage, &library.album).await;

    let rows = track_files::recorded(&storage, library.tracks[3]).await;
    assert_eq!(
        (
            (1, 1),
            vec![library.home("04 - Climbing.flac").display().to_string()],
            (false, false),
        ),
        (
            (summary.added, summary.removed),
            rows,
            (copy.exists(), bonus.exists()),
        ),
        "the rescan deletes the copy and moves the bonus track into the album's folder, \
         as the adopt does",
    );
}

#[tokio::test]
async fn a_held_file_outside_the_album_folder_moves_in_when_its_copy_is_removed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android", "Lull"]).await;
    let elsewhere = library.path("Radiohead/OK Computer (Bonus)");
    let outside = held_in_two_folders(&storage, &library, &elsewhere).await;
    let copy = library.path("Radiohead/OK Computer (Copy)/03 Lull.flac");
    flac(&copy, fixture(3, "Lull"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    let rows = track_files::recorded(&storage, library.tracks[2]).await;
    let moved = rows.first().map(PathBuf::from);
    assert_eq!(
        (1, Some(library.home("")), Some(true), (false, false, false),),
        (
            rows.len(),
            rows.first().and_then(|row| parent_of(row)),
            moved.map(|moved| moved.exists()),
            (copy.exists(), outside.exists(), elsewhere.exists()),
        ),
        "the copy goes, the held file moves into the album's folder with its row, and its \
         emptied folder goes",
    );
}

#[tokio::test]
async fn a_kept_unit_file_in_the_album_folder_takes_its_scheme_name_when_its_twin_is_removed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android", "Lull"]).await;
    let lull = library.home("03 - Lull.flac");
    flac(&lull, fixture(3, "Lull"));
    track_files::record(&storage, library.tracks[2], &lull, QualityTier::Flac).await;
    let airbag_kept = library.home("01 - Exit Music.flac");
    let airbag_twin = library.home("02 - Airbag.flac");
    let paranoid_kept = library.home("02 - Karma Police.flac");
    let paranoid_twin = library.home("03 - Paranoid Android.flac");
    for (path, number, title) in [
        (&airbag_kept, 1, "Airbag"),
        (&airbag_twin, 1, "Airbag"),
        (&paranoid_kept, 2, "Paranoid Android"),
        (&paranoid_twin, 2, "Paranoid Android"),
    ] {
        flac(path, fixture(number, title));
    }

    adopt(
        &storage,
        &library.album,
        &[
            airbag_kept.clone(),
            airbag_twin.clone(),
            paranoid_kept.clone(),
            paranoid_twin.clone(),
        ],
    )
    .await;

    let airbag = library.home("01 - Airbag.flac");
    let paranoid = library.home("02 - Paranoid Android.flac");
    let events: BTreeSet<(String, String)> =
        track_files::settled_events(&storage, library.album.id)
            .await
            .into_iter()
            .collect();
    assert_eq!(
        (
            vec![airbag.display().to_string()],
            vec![paranoid.display().to_string()],
            (false, false, false, false),
            BTreeSet::from([
                (
                    "moved".to_owned(),
                    track_files::detail(&[("from", &airbag_kept), ("to", &airbag)])
                ),
                (
                    "moved".to_owned(),
                    track_files::detail(&[("from", &paranoid_kept), ("to", &paranoid)])
                ),
                (
                    "removed_copy".to_owned(),
                    track_files::detail(&[("from", &airbag_twin), ("kept", &airbag)])
                ),
                (
                    "removed_copy".to_owned(),
                    track_files::detail(&[("from", &paranoid_twin), ("kept", &paranoid)])
                ),
            ]),
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            track_files::recorded(&storage, library.tracks[1]).await,
            (
                airbag_kept.exists(),
                airbag_twin.exists(),
                paranoid_kept.exists(),
                paranoid_twin.exists()
            ),
            events,
        ),
        "each song's twin is deleted and the copy kept under another song's name takes its \
         own scheme name in the album's folder",
    );
}

#[tokio::test]
async fn a_held_file_in_the_album_folder_under_another_name_takes_its_scheme_name_when_its_copy_is_removed()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 Airbag.flac");
    flac(&held, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    let copy = library.path("Radiohead/OK Computer (Copy)/01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    let named = library.home("01 - Airbag.flac");
    assert_eq!(
        (
            vec![named.display().to_string()],
            (false, false, true),
            vec![
                (
                    "removed_copy".to_owned(),
                    track_files::detail(&[("from", &copy), ("kept", &named)])
                ),
                (
                    "moved".to_owned(),
                    track_files::detail(&[("from", &held), ("to", &named)])
                ),
            ],
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), copy.exists(), named.exists()),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the copy goes and the held file it copied takes the scheme's name in its folder, \
         its row relocated",
    );
}

#[tokio::test]
async fn a_better_copy_in_the_album_folder_takes_its_scheme_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let lossless = library.home("Airbag.flac");
    flac(
        &lossless,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    let named = library.home("01 - Airbag.flac");
    assert_eq!(
        (vec![named.display().to_string()], (false, false, true)),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), lossless.exists(), named.exists()),
        ),
        "the better copy in the album's folder replaces the MP3 under the scheme's name",
    );
}

#[tokio::test]
async fn a_better_copy_in_the_album_folder_takes_the_replaced_file_s_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.flac");
    flac_with_format(&held, 16, 44_100, None);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    let better = library.home("01 Airbag [24-96].flac");
    flac_with_format(&better, 24, 96_000, None);

    adopt(&storage, &library.album, std::slice::from_ref(&better)).await;

    let bit_depth = lofty::read_from_path(&held)
        .expect("the named file reads")
        .properties()
        .bit_depth();
    assert_eq!(
        (vec![held.display().to_string()], false, Some(24)),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            better.exists(),
            bit_depth,
        ),
        "the better copy is renamed over the file it replaces, which holds the scheme's name",
    );
}

#[tokio::test]
async fn a_kept_held_file_whose_scheme_name_another_file_holds_stays_recorded_under_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 Airbag.flac");
    flac(&held, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    let stranger = library.home("01 - Airbag.flac");
    std::fs::write(&stranger, b"not this album's file").expect("a file holds the name");
    let copy = library.path("Radiohead/OK Computer (Copy)/01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (
            vec![held.display().to_string()],
            (true, false),
            b"not this album's file".to_vec(),
            vec![(
                "removed_copy".to_owned(),
                track_files::detail(&[("from", &copy), ("kept", &held)])
            )],
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), copy.exists()),
            std::fs::read(&stranger).expect("the other file reads"),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the copy goes, and the held file stays recorded under its own name since another \
         file holds the scheme's",
    );
}

#[tokio::test]
async fn a_better_copy_in_the_album_folder_whose_scheme_name_another_file_holds_replaces_where_it_lies()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let stranger = library.home("01 - Airbag.flac");
    std::fs::write(&stranger, b"not this album's file").expect("a file holds the name");
    let lossless = library.home("Airbag.flac");
    flac(
        &lossless,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    assert_eq!(
        (
            vec![lossless.display().to_string()],
            (false, true),
            b"not this album's file".to_vec(),
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), lossless.exists()),
            std::fs::read(&stranger).expect("the other file reads"),
        ),
        "the better copy replaces the MP3 from where it lies and the other file keeps the \
         scheme's name",
    );
}

#[tokio::test]
async fn a_landing_in_the_album_folder_that_is_no_kept_copy_keeps_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let kept = library.home("01 - Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let copy = library.path("Radiohead/OK Computer (Copy)/01 Airbag.flac");
    flac(&copy, fixture(1, "Airbag"));
    let landing = library.home("02 Paranoid Android.flac");
    flac(&landing, fixture(2, "Paranoid Android"));

    adopt(&storage, &library.album, &[copy.clone(), landing.clone()]).await;

    assert_eq!(
        (vec![landing.display().to_string()], false),
        (
            track_files::recorded(&storage, library.tracks[1]).await,
            copy.exists()
        ),
        "a file the scan adopts in the album's folder keeps its name: only a kept copy is \
         renamed",
    );
}

#[tokio::test]
async fn a_kept_copy_already_at_its_scheme_name_is_not_moved() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Lull"]).await;
    let lull = library.home("02 - Lull.flac");
    flac(&lull, fixture(2, "Lull"));
    track_files::record(&storage, library.tracks[1], &lull, QualityTier::Flac).await;
    let named = library.home("01 - Airbag.flac");
    let twin = library.home("01 Airbag.flac");
    flac(&named, fixture(1, "Airbag"));
    flac(&twin, fixture(1, "Airbag"));

    adopt(&storage, &library.album, &[named.clone(), twin.clone()]).await;

    assert_eq!(
        (
            vec![named.display().to_string()],
            false,
            vec![(
                "removed_copy".to_owned(),
                track_files::detail(&[("from", &twin), ("kept", &named)])
            )],
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            twin.exists(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the twin goes and the kept file already at the scheme's name stays there, unmoved",
    );
}

#[tokio::test]
async fn a_copy_in_the_album_folder_and_a_held_file_outside_leave_one_recorded_file_in_the_folder()
{
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android", "Lull"]).await;
    let elsewhere = library.path("Radiohead/OK Computer (Bonus)");
    let outside = held_in_two_folders(&storage, &library, &elsewhere).await;
    let copy = library.home("03 Lull.flac");
    flac(&copy, fixture(3, "Lull"));

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    let rows = track_files::recorded(&storage, library.tracks[2]).await;
    let in_folder = std::fs::read_dir(library.home(""))
        .expect("the album folder reads")
        .count();
    assert_eq!(
        (1, Some(library.home("")), Some(true), false, 3),
        (
            rows.len(),
            rows.first().and_then(|row| parent_of(row)),
            rows.first().map(|row| Path::new(row).exists()),
            outside.exists(),
            in_folder,
        ),
        "the album's folder holds one file of the track, recorded on it, and the name \
         outside it is gone",
    );
}

#[tokio::test]
async fn a_better_copy_stays_unrecorded_where_it_lies_when_another_file_holds_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let stranger = library.home("01 - Airbag.flac");
    std::fs::write(&stranger, b"not this album's file").expect("a file holds the name");
    let lossless = library.path("Radiohead/OK Computer [FLAC]/01 Airbag.flac");
    flac(
        &lossless,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&lossless)).await;

    assert_eq!(
        (
            (true, true),
            b"not this album's file".to_vec(),
            vec![held.display().to_string()],
        ),
        (
            (held.exists(), lossless.exists()),
            std::fs::read(&stranger).expect("the other file reads"),
            track_files::recorded(&storage, library.tracks[0]).await,
        ),
        "the better copy cannot take the scheme's name another file holds, so it stays \
         unrecorded and the track keeps its file",
    );
}

#[tokio::test]
async fn a_unit_whose_replaced_row_changed_meanwhile_records_its_files_where_they_lie() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let held = library.home("01 - Airbag.mp3");
    mp3(
        &held,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let folder = library.path("Radiohead/OK Computer [FLAC]");
    let lossless = folder.join("01 Airbag.flac");
    flac(
        &lossless,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );
    let landing = folder.join("02 Paranoid Android.flac");
    flac(&landing, fixture(2, "Paranoid Android"));
    // The replaced row's delete matches nothing, as when the row changed after the read.
    sqlx::query(
        "CREATE TRIGGER keep_track_files BEFORE DELETE ON track_files
         BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("the trigger");

    adopt(
        &storage,
        &library.album,
        &[lossless.clone(), landing.clone()],
    )
    .await;

    let in_folder: BTreeSet<PathBuf> = std::fs::read_dir(library.home(""))
        .expect("the album folder reads")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    assert_eq!(
        (
            vec![held.display().to_string()],
            vec![landing.display().to_string()],
            BTreeSet::from([held.clone()]),
            (true, true),
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            track_files::recorded(&storage, library.tracks[1]).await,
            in_folder,
            (lossless.exists(), landing.exists()),
        ),
        "the refused unit removes the names it staged and records its landing file where \
         it lies, the better copy unrecorded",
    );
}

#[tokio::test]
async fn a_held_file_moved_by_recording_id_takes_the_title_as_a_unit_file_would() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android", "Lull"]).await;
    for (index, title) in [(1, "Paranoid Android"), (2, "Lull")] {
        let number = u32::try_from(index + 1).expect("fits");
        let kept = library.home(&format!("0{number} - {title}.flac"));
        flac(&kept, fixture(number, title));
        track_files::record(&storage, library.tracks[index], &kept, QualityTier::Flac).await;
    }
    let shouted = Fixture {
        recording: Some(STEREO),
        ..fixture(1, "AIRBAG")
    };
    let outside = library.path("Radiohead/OK Computer (Bonus)/01 Airbag.flac");
    flac(&outside, shouted);
    track_files::record(&storage, library.tracks[0], &outside, QualityTier::Flac).await;
    let copy = library.path("Radiohead/OK Computer (Copy)/01 Airbag.flac");
    flac(&copy, shouted);

    adopt(&storage, &library.album, std::slice::from_ref(&copy)).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let moved = rows
        .first()
        .map(PathBuf::from)
        .expect("the track holds a file");
    let tags = lofty::read_from_path(&moved).expect("the moved file reads");
    let title = tags
        .primary_tag()
        .and_then(|tag| tag.title().map(std::borrow::Cow::into_owned));
    assert_eq!(
        (Some(library.home("")), Some("Airbag".to_owned())),
        (moved.parent().map(|parent| parent.join("")), title),
        "a held file whose recording id and number and title as written all name its \
         track takes the track's title when it moves, as a unit file would",
    );
}

fn download<W>(write: W) -> (TempDir, FakeDownloadClient, PathBuf)
where
    W: FnOnce(&Path),
{
    let downloads = TempDir::new().expect("downloads");
    let release = downloads.path().join("OK Computer [FLAC]");
    std::fs::create_dir_all(&release).expect("mkdir the release");
    write(&release);
    let client = FakeDownloadClient::completed(DOWNLOAD, "OK Computer", release.clone());
    (downloads, client, release)
}

async fn import(
    storage: &Storage,
    album: &Album,
    client: &FakeDownloadClient,
) -> Vec<MusicImportOutcome> {
    try_import(storage, album, client)
        .await
        .expect("the import runs")
}

async fn try_import(
    storage: &Storage,
    album: &Album,
    client: &FakeDownloadClient,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let (bus, _dispatch) = common::quiet_bus();
    let listings = bare_mp3_lengths(storage, album).await;
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            client,
            DOWNLOAD,
            &album_hint(album),
            Listings::Ask(&listings),
            at(5_000),
        )
        .await
}

// MusicBrainz listing every track of the album also at a bare MP3's 78 ms, so
// a download's copy of a held bare MP3 claims its track by its length too.
async fn bare_mp3_lengths(storage: &Storage, album: &Album) -> FakeMusicMetadataProvider {
    let tracks = storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("the album's tracks");
    let listed = tracks
        .into_iter()
        .map(|track| TrackMetadata {
            mb_id: None,
            disc_number: track.disc_number,
            track_number: track.track_number,
            title: track.title,
            artist_credit: "Radiohead".to_owned(),
            duration_ms: Some(78),
        })
        .collect();
    FakeMusicMetadataProvider::new().with_release_group_listings(
        album.mb_id.as_ref().expect("the album's release group"),
        listed,
    )
}

fn album_hint(album: &Album) -> AlbumMatchHint {
    AlbumMatchHint {
        album_id: Some(album.id),
        grab_id: None,
    }
}

fn album_tag(path: &Path) -> Option<String> {
    lofty::read_from_path(path)
        .expect("the file reads")
        .primary_tag()
        .and_then(|tag| tag.album().map(std::borrow::Cow::into_owned))
}

fn held_mp3(library: &Library) -> PathBuf {
    held_mp3_at(&library.home("01 - Airbag.mp3"))
}

fn lossless(release: &Path) -> PathBuf {
    let source = release.join("01 Airbag.flac");
    flac(
        &source,
        Fixture {
            album: "OK Computer (Remastered)",
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );
    source
}

#[tokio::test]
async fn a_download_with_a_lossless_copy_of_a_held_track_replaces_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let bytes = std::fs::read(&source).expect("the download reads");

    let outcomes = import(&storage, &library.album, &client).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    let upgraded = storage
        .track_history()
        .by_track(library.tracks[0])
        .await
        .expect("history")
        .into_iter()
        .any(|row| row.kind == TrackHistoryKind::Upgraded);
    assert_eq!(
        (
            vec![Some((
                landed.display().to_string(),
                held.display().to_string()
            ))],
            1,
            Some(library.home("")),
            (false, true),
            true,
            true,
            vec![(
                "replaced".to_owned(),
                track_files::detail(&[("from", &held), ("kept", &landed)])
            )],
        ),
        (
            outcomes.iter().map(replaced).collect::<Vec<_>>(),
            rows.len(),
            landed.parent().map(|parent| parent.join("")),
            (held.exists(), landed.exists()),
            unchanged(&source, &bytes),
            upgraded,
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the FLAC takes the track in the album's folder under the scheme's name, the MP3 \
         goes, and the download keeps its file and its bytes",
    );
}

#[tokio::test]
async fn a_replacement_brought_by_a_download_is_retagged_on_a_private_copy() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let bytes = std::fs::read(&source).expect("the download reads");

    import(&storage, &library.album, &client).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    assert_eq!(
        (Some("OK Computer".to_owned()), false, true),
        (
            album_tag(&landed),
            inode(&landed) == inode(&source),
            unchanged(&source, &bytes),
        ),
        "the better copy takes the album's tags on a copy of its own, and the download \
         keeps its bytes",
    );
}

fn replaced(outcome: &MusicImportOutcome) -> Option<(String, String)> {
    match outcome {
        MusicImportOutcome::Replaced {
            landed, replaced, ..
        } => Some((landed.path.clone(), replaced.clone())),
        _ => None,
    }
}

#[tokio::test]
async fn a_download_lands_missing_tracks_in_the_folder_the_album_already_uses() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let folder = library.path("Radiohead/OK Computer [1997 Remaster]");
    let kept = folder.join("01 Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| {
        source = release.join("02 Paranoid Android.flac");
        flac(
            &source,
            Fixture {
                album: "OK Computer (Remastered)",
                ..fixture(2, "Paranoid Android")
            },
        );
    });
    let bytes = std::fs::read(&source).expect("the download reads");

    let outcomes = import(&storage, &library.album, &client).await;

    let rows = track_files::recorded(&storage, library.tracks[1]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    assert_eq!(
        (
            true,
            Some(folder.join("02 - Paranoid Android.flac")),
            false,
            true,
        ),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Imported { .. }]),
            Some(landed),
            library.home("").exists(),
            unchanged(&source, &bytes),
        ),
        "the missing track lands beside the album's other file under the scheme's name, \
         and the naming scheme's folder stays unmade",
    );
}

#[tokio::test]
async fn an_imported_file_keeps_the_downloads_inode_and_tags() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let kept = library.path("Radiohead/OK Computer [1997 Remaster]/01 Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| {
        source = release.join("02 Paranoid Android.flac");
        flac(
            &source,
            Fixture {
                album: "OK Computer (Remastered)",
                ..fixture(2, "Paranoid Android")
            },
        );
    });

    import(&storage, &library.album, &client).await;

    let rows = track_files::recorded(&storage, library.tracks[1]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    assert_eq!(
        (true, Some("OK Computer (Remastered)".to_owned())),
        (inode(&landed) == inode(&source), album_tag(&landed)),
        "a gap-filling download lands hardlinked to its own file, its tags untouched",
    );
}

#[tokio::test]
async fn a_placed_but_unrecorded_replacement_is_taken_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let placed = library.home("01 - Airbag.flac");
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (vec![placed.display().to_string()], false),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            held.exists()
        ),
        "the next pass takes the better copy it placed: {outcomes:?}",
    );
}

// The copy a stopped pass placed carries the album's tags, so only its audio
// matches the download's.
#[tokio::test]
async fn a_placed_but_unrecorded_retagged_replacement_is_taken_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let (_downloads, client, _release) = download(|release| {
        lossless(release);
    });
    let placed = library.home("01 - Airbag.flac");
    flac(
        &placed,
        Fixture {
            length_ms: Some(78),
            ..fixture(1, "Airbag")
        },
    );

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (vec![placed.display().to_string()], false),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            held.exists()
        ),
        "the next pass takes the retagged copy it placed: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_replacement_whose_retag_is_refused_keeps_the_held_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| {
        source = lossless(release);
        // More metadata blocks than the audio check walks, so it refuses the retag.
        let mut bytes = std::fs::read(&source).expect("read the download");
        bytes.splice(42..42, [1_u8, 0, 0, 0].repeat(1_100));
        std::fs::write(&source, bytes).expect("pad the download");
    });
    let downloaded = std::fs::read(&source).expect("the download's bytes");

    let outcomes = import(&storage, &library.album, &client).await;

    let folder = std::fs::read_dir(held.parent().expect("the album's folder"))
        .expect("list the album's folder")
        .map(|entry| entry.expect("an entry").path())
        .collect::<Vec<_>>();
    assert_eq!(
        (vec![held.display().to_string()], vec![held.clone()], true),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            folder,
            std::fs::read(&source).expect("the download stays") == downloaded,
        ),
        "a refused retag keeps the held file and row, leaves no copy and the download as it was: \
         {outcomes:?}",
    );
}

#[tokio::test]
async fn a_too_long_destination_names_the_path_in_the_album_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let deep = TempDir::new().expect("a deep folder");
    let base = (0..19).fold(deep.path().to_path_buf(), |folder, _level| {
        folder.join("d".repeat(200))
    });
    std::fs::create_dir_all(&base).expect("mkdir the deep folder");
    let root = TempDir::new_in(&base).expect("library root");
    let library = library_in(&storage, &["Airbag", "Paranoid Android"], root).await;
    // Room for the held file's name in the album's folder, not for the landing's.
    let artist = library.path("Radiohead");
    let home = artist.join("a".repeat(4_080 - artist.as_os_str().len() - 1));
    let held = held_mp3_at(&home.join("a.mp3"));
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let (_downloads, client, _release) = download(|release| {
        flac(
            &release.join("02 Paranoid Android.flac"),
            Fixture {
                length_ms: Some(78),
                ..fixture(2, "Paranoid Android")
            },
        );
    });

    let imported = try_import(&storage, &library.album, &client).await;

    let named = home
        .join("02 - Paranoid Android.flac")
        .display()
        .to_string();
    assert!(
        matches!(
            &imported,
            Err(ImportError::File(cider_import::fs::FileOpError::Io { path, .. })) if *path == named
        ),
        "the refusal names the over-long path in the album's folder, {named}: {imported:?}",
    );
}

#[tokio::test]
async fn a_taken_over_copy_whose_record_fails_stays_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let placed = library.home("01 - Airbag.flac");
    std::fs::hard_link(&source, &placed).expect("the stopped pass placed its copy");
    sqlx::query(
        "CREATE TRIGGER settle_record_fails BEFORE INSERT ON activity_event \
         BEGIN SELECT RAISE(ABORT, 'the record is refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the failing write");

    let imported = try_import(&storage, &library.album, &client).await;

    assert_eq!(
        (true, vec![held.display().to_string()], (true, true)),
        (
            imported.is_err(),
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), placed.exists()),
        ),
        "a copy this pass did not place stays on disk, unrecorded, when its record fails",
    );
}

#[tokio::test]
async fn a_copy_another_row_records_is_never_taken_over() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let placed = library.home("01 - Airbag.flac");
    std::fs::hard_link(&source, &placed).expect("a file with the download's bytes");
    track_files::record(&storage, library.tracks[1], &placed, QualityTier::Flac).await;

    let outcomes = try_import(&storage, &library.album, &client).await;

    assert_eq!(
        (
            vec![held.display().to_string()],
            vec![placed.display().to_string()],
            (true, true),
        ),
        (
            track_files::recorded(&storage, library.tracks[0]).await,
            track_files::recorded(&storage, library.tracks[1]).await,
            (held.exists(), placed.exists()),
        ),
        "a file another row records is never taken over: {outcomes:?}",
    );
}

// A restart or a dropped manual-import request leaves such a copy.
#[tokio::test]
async fn a_placed_but_unrecorded_copy_is_adopted_on_the_next_pass() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let kept = library.home("01 Airbag.flac");
    flac(&kept, fixture(1, "Airbag"));
    track_files::record(&storage, library.tracks[0], &kept, QualityTier::Flac).await;
    let (_downloads, client, _release) = download(|release| {
        flac(
            &release.join("02 Paranoid Android.flac"),
            Fixture {
                album: "OK Computer (Remastered)",
                ..fixture(2, "Paranoid Android")
            },
        );
    });
    import(&storage, &library.album, &client).await;
    let row = storage
        .track_files()
        .by_track(library.tracks[1])
        .await
        .expect("rows")
        .pop()
        .expect("the first pass landed track 2");
    assert!(
        storage
            .track_files()
            .delete_vanished(row.id, &row.path, library.tracks[1], at(5_001))
            .await
            .expect("drop the row"),
        "the row is dropped, its file left in place",
    );
    assert!(
        Path::new(&row.path).exists(),
        "the placed copy stays on disk"
    );

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (vec![row.path.clone()], false),
        (
            track_files::recorded(&storage, library.tracks[1]).await,
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, MusicImportOutcome::Conflict { .. })),
        ),
        "the next pass adopts the copy it placed, never a conflict: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_better_copy_named_as_the_held_file_takes_its_name_after_the_write() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = library.home("01 - Airbag.flac");
    flac_with_format(&held, 16, 44_100, None);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| {
        source = release.join("01 Airbag.flac");
        flac_with_format(&source, 24, 96_000, None);
    });

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (
            vec![Some((
                held.display().to_string(),
                held.display().to_string()
            ))],
            vec![held.display().to_string()],
            Some(24),
            vec![(
                "replaced".to_owned(),
                track_files::detail(&[("from", &held), ("kept", &held)])
            )],
        ),
        (
            outcomes.iter().map(replaced).collect::<Vec<_>>(),
            track_files::recorded(&storage, library.tracks[0]).await,
            lofty::read_from_path(&held)
                .expect("the file at the name reads")
                .properties()
                .bit_depth(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the 24-bit copy takes the 16-bit file's own name once its row is replaced",
    );
}

#[tokio::test]
async fn a_replacement_whose_held_row_changed_meanwhile_leaves_every_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let (_downloads, client, _release) = download(|release| {
        lossless(release);
    });
    sqlx::query(
        "CREATE TRIGGER held_row_changed BEFORE DELETE ON track_files \
         BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the changed row");

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (
            vec![Some(true)],
            vec![held.display().to_string()],
            (true, false),
            Vec::<(String, String)>::new(),
        ),
        (
            contested_held(&outcomes),
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), library.home("01 - Airbag.flac").exists()),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the held file and its row stay, and the copy staged for it is removed",
    );
}

#[tokio::test]
async fn a_replacement_whose_write_fails_removes_its_placed_copy() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let (_downloads, client, _release) = download(|release| {
        lossless(release);
    });
    sqlx::query(
        "CREATE TRIGGER settle_record_fails BEFORE INSERT ON activity_event \
         BEGIN SELECT RAISE(ABORT, 'the record is refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the failing write");

    let imported = try_import(&storage, &library.album, &client).await;

    assert_eq!(
        (true, vec![held.display().to_string()], (true, false)),
        (
            imported.is_err(),
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), library.home("01 - Airbag.flac").exists()),
        ),
        "the failed write is the import's error, the held file and its row stay, and the \
         copy placed for it is removed",
    );
}

#[tokio::test]
async fn a_better_copy_whose_name_another_file_holds_stays_in_its_download() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3_at(&library.home("01 Airbag.mp3"));
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let stranger = library.home("01 - Airbag.flac");
    std::fs::write(&stranger, b"another file").expect("write the other file");
    let (_downloads, client, _release) = download(|release| {
        lossless(release);
    });

    let outcomes = import(&storage, &library.album, &client).await;

    assert_eq!(
        (true, vec![held.display().to_string()], (true, true),),
        (
            matches!(outcomes.as_slice(), [MusicImportOutcome::Conflict { .. }]),
            track_files::recorded(&storage, library.tracks[0]).await,
            (held.exists(), unchanged(&stranger, b"another file")),
        ),
        "the held file stays and the file holding the better copy's name is a conflict, \
         never overwritten",
    );
}

#[tokio::test]
async fn a_worse_or_equal_download_copy_still_reports_a_held_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag", "Paranoid Android"]).await;
    let mut kept = Vec::new();
    for (index, title) in [(0, "Airbag"), (1, "Paranoid Android")] {
        let number = u32::try_from(index + 1).expect("fits");
        // Not the scheme's name, which an import takes for its own file landed earlier.
        let held = library.home(&format!("0{number} {title}.flac"));
        flac(&held, fixture(number, title));
        track_files::record(&storage, library.tracks[index], &held, QualityTier::Flac).await;
        kept.push(held);
    }
    let mut sources = Vec::new();
    let (_downloads, client, _release) = download(|release| {
        let worse = release.join("01 Airbag.mp3");
        mp3(&worse, fixture(1, "Airbag"));
        let equal = release.join("02 Paranoid Android.flac");
        flac(&equal, fixture(2, "Paranoid Android"));
        sources = vec![worse, equal];
    });

    let outcomes = import(&storage, &library.album, &client).await;

    let mut rows = Vec::new();
    for track in &library.tracks {
        rows.extend(track_files::recorded(&storage, *track).await);
    }
    assert_eq!(
        (
            vec![Some(true), Some(true)],
            kept.iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>(),
            vec![true, true],
            Vec::<(String, String)>::new(),
        ),
        (
            outcomes
                .iter()
                .map(|outcome| match outcome {
                    MusicImportOutcome::ContestedSlot { held, .. } => Some(*held),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            rows,
            sources.iter().map(|path| path.exists()).collect::<Vec<_>>(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "an MP3 worse than the held FLAC and a FLAC as good as it each report the held \
         track, and every file stays where it is",
    );
}

#[tokio::test]
async fn a_replacement_of_a_hardlinked_held_file_leaves_the_download_bytes_unchanged() {
    use std::os::unix::fs::MetadataExt as _;

    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let seeding = TempDir::new().expect("an earlier download");
    let earlier = held_mp3_at(&seeding.path().join("01 Airbag.mp3"));
    let earlier_bytes = std::fs::read(&earlier).expect("the earlier download reads");
    let held = library.home("01 - Airbag.mp3");
    std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
    std::fs::hard_link(&earlier, &held).expect("the held file links the earlier download");
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let mut source = PathBuf::new();
    let (_downloads, client, _release) = download(|release| source = lossless(release));
    let bytes = std::fs::read(&source).expect("the download reads");

    import(&storage, &library.album, &client).await;

    let rows = track_files::recorded(&storage, library.tracks[0]).await;
    let landed = PathBuf::from(rows.first().expect("the track holds a file"));
    let links = std::fs::metadata(&earlier).map(|meta| meta.nlink()).ok();
    assert_eq!(
        (false, true, Some(1), true, false),
        (
            held.exists(),
            unchanged(&earlier, &earlier_bytes),
            links,
            unchanged(&source, &bytes),
            inode(&landed) == inode(&source),
        ),
        "the held name goes while the earlier download keeps its bytes, and the retag \
         writes a private copy, never the new download's inode",
    );
}

// The scan's settle holds the turn; the import's replacement waits for it. An
// import on a turn of its own finishes well inside the yields given it.
#[tokio::test]
async fn an_import_replacement_waits_for_a_running_scan_settle() {
    const TURNS_A_FREE_IMPORT_NEEDS: usize = 100_000;
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Airbag"]).await;
    let held = held_mp3(&library);
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Mp3_V0).await;
    let (_downloads, client, _release) = download(|release| {
        lossless(release);
    });
    let adoptions = AdoptionLock::default();
    let settling = adoptions.turn().await;

    let import = tokio::spawn({
        let storage = storage.clone();
        let album = library.album.clone();
        let adoptions = adoptions.clone();
        async move {
            let (bus, _dispatch) = common::quiet_bus();
            let listings = bare_mp3_lengths(&storage, &album).await;
            MusicImportPipeline::new(&storage, &bus, &[], adoptions)
                .on_download_complete(
                    &client,
                    DOWNLOAD,
                    &album_hint(&album),
                    Listings::Ask(&listings),
                    at(5_000),
                )
                .await
                .expect("the import runs")
        }
    });
    for _ in 0..TURNS_A_FREE_IMPORT_NEEDS {
        if import.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let waited = (!import.is_finished(), held.exists());
    drop(settling);
    let outcomes = import.await.expect("the import task joins");

    assert_eq!(
        ((true, true), vec![true], false),
        (
            waited,
            outcomes
                .iter()
                .map(|outcome| replaced(outcome).is_some())
                .collect::<Vec<_>>(),
            held.exists(),
        ),
        "the import replaces nothing while the settle holds the turn, then replaces the MP3",
    );
}

fn unchanged(path: &Path, bytes: &[u8]) -> bool {
    std::fs::read(path).is_ok_and(|now| now == bytes)
}

fn inode(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).map(|meta| meta.ino()).ok()
}

fn contested_held(outcomes: &[MusicImportOutcome]) -> Vec<Option<bool>> {
    outcomes
        .iter()
        .map(|outcome| match outcome {
            MusicImportOutcome::ContestedSlot { held, .. } => Some(*held),
            _ => None,
        })
        .collect()
}

fn held_mp3_at(path: &Path) -> PathBuf {
    mp3(
        path,
        Fixture {
            length_ms: None,
            ..fixture(1, "Airbag")
        },
    );
    path.to_path_buf()
}

#[tokio::test]
async fn the_right_copy_survives_a_scan_after_a_wrong_song_took_cider_s_names() {
    let instrumental = Some("Living The Dream (Instrumental)");
    for (title, recording) in [
        (instrumental, Some(MONO)),
        (instrumental, None),
        (None, None),
    ] {
        assert_eq!(
            (recording.map(str::to_owned), true),
            named_then_adopted(title, recording).await,
            "the wrong song never says that it is the track's recording, so the right one is no \
             copy",
        );
    }
}

// A song of `title` that is as long as the track and names `recording` takes cider's names, and
// then the scan finds the track's own: the recording the first names now, and whether the second
// is still there.
async fn named_then_adopted(
    title: Option<&'static str>,
    recording: Option<&'static str>,
) -> (Option<String>, bool) {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &["Living The Dream"]).await;
    let held = library.home("01 - Living The Dream.flac");
    flac(
        &held,
        Fixture {
            title,
            recording,
            ..fixture(1, "Living The Dream")
        },
    );
    track_files::record(&storage, library.tracks[0], &held, QualityTier::Flac).await;
    storage
        .library_settings()
        .put(
            &LibrarySettingsUpdate {
                tidy_music_folders: false,
                tag_music_files: true,
            },
            4_000,
        )
        .await
        .expect("names in songs go on");
    let (folders, adoptions) = ([library.root.path().to_path_buf()], AdoptionLock::default());
    let stopping = AtomicBool::new(false);
    let mut run = Run::open(&storage, &folders, &adoptions, &stopping)
        .await
        .expect("the run opens");
    while let Step::Turn(_) = run.next_step().await.expect("a turn") {}
    let genuine = library.path("Radiohead/Living The Dream/01 Living The Dream.flac");
    flac(
        &genuine,
        Fixture {
            recording: Some(STEREO),
            length_ms: Some(LENGTH_MS + 130),
            ..fixture(1, "Living The Dream")
        },
    );

    adopt(&storage, &library.album, std::slice::from_ref(&genuine)).await;

    (recording_of(&held), genuine.exists())
}

fn recording_of(path: &Path) -> Option<String> {
    lofty::read_from_path(path)
        .expect("the song reads")
        .primary_tag()
        .and_then(|tag| tag.get_string(ItemKey::MusicBrainzRecordingId))
        .map(str::to_owned)
}
