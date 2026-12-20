// A held whole-album image in the library-scan adopt, the album rescan and the review proof, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{Album, MediaType, QualityProfile, QualityTier, ReleaseType};
use cider_import::music::{HeldFiles, MusicImportPipeline};
use cider_import::{AdoptionLock, AlbumIdentity, AlbumRescanSummary, UnitFiles};
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const NIGHT_WORKS: Shape = Shape {
    artist: "Layo & Bushwacka!",
    artist_mb: "0d6b3a4e-9f41-4c8e-a5b2-3e7f1c9d8a60",
    album: "Night Works",
    release_group: "f6734b56-c522-325f-ba5b-95984b235970",
    tracks: &[
        ("Vinyl", 44_493),
        ("Ladies and Gentlemen", 78_933),
        ("Shining Through", 413_573),
        ("Sahara", 42_560),
        ("We Meet at Last", 342_706),
        ("Mainlining", 72_800),
        ("Let the Good Times Roll", 214_360),
        ("All Night Long", 341_973),
        ("Strike", 7_493),
        ("Sleepy Language", 340_200),
        ("Blind Tiger", 378_000),
        ("Automate", 51_733),
        ("Love Story", 312_933),
        ("2mrw", 252_240),
        (
            "Love Story (vs. Finally) (Bushwacka! bootleg version)",
            474_373,
        ),
        ("It’s Up to You (Shining Through) (radio mix)", 196_066),
        ("Let the Good Times Roll (reworked)", 218_373),
        ("Where Did We Go Wrong?", 439_693),
    ],
    recording: (2, LADIES_AND_GENTLEMEN),
};

const BRAVE_NU_WORLD: Shape = Shape {
    artist: "Nu:Tone",
    artist_mb: "7c1e9b52-3a0d-4f6e-8b27-5d4c3a2b1f09",
    album: "Brave Nu World",
    release_group: "81cceb86-e3ed-34b1-96e8-10b8c4439339",
    tracks: &[
        ("Seven Years", 302_666),
        ("Right Now", 332_613),
        ("Heaven Sent", 270_266),
        ("Can We?", 356_320),
        ("Three Bags Full", 298_760),
        ("New Boy", 249_080),
        ("Strange Encounter", 318_106),
        ("Countdown", 268_520),
        ("Ebb+Flow", 357_720),
        ("Breathless", 337_200),
        ("All Over the World", 291_560),
        ("Feel It", 293_173),
        ("Spread Love (Nu:Tone remix)", 443_200),
    ],
    recording: (7, STRANGE_ENCOUNTER),
};

const LADIES_AND_GENTLEMEN: &str = "aea8a148-0dc7-4a56-8a0c-f3fa47bed1ef";
const STRANGE_ENCOUNTER: &str = "0ceea6e2-ca02-4b4c-a478-c544493af900";
const IMAGE_MS: u64 = 4_222_507;
const PENDING_MS: u64 = 78_994;

// MPEG-1 layer III at 320 kbps and 44.1 kHz, no CRC: 1,044 bytes a frame.
const MP3_320_HEADER: [u8; 4] = [0xFF, 0xFB, 0xE0, 0x00];
const MP3_320_FRAME: usize = 1_044;
const MP3_320_BYTES_PER_MS: u64 = 40;

struct Shape {
    artist: &'static str,
    artist_mb: &'static str,
    album: &'static str,
    release_group: &'static str,
    tracks: &'static [(&'static str, u64)],
    // The track number whose recording id the library stores, and the id.
    recording: (u16, &'static str),
}

struct Library {
    root: TempDir,
    album: Album,
    tracks: Vec<i64>,
}

impl Library {
    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn track(&self, number: u16) -> i64 {
        self.tracks[usize::from(number - 1)]
    }
}

// The album of `shape`; its artist ranks FLAC above MP3, as the seeded music
// profile does.
async fn library(storage: &Storage, shape: &Shape) -> Library {
    let root = TempDir::new().expect("library root");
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
            name: shape.artist,
            sort_name: shape.artist,
            mb_id: Some(shape.artist_mb),
        },
    )
    .await;
    let (with_recording, recording) = shape.recording;
    let tracks: Vec<TrackSpec<'_>> = (1..)
        .zip(shape.tracks)
        .map(|(number, (title, length_ms))| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(i64::try_from(*length_ms).expect("fits")),
            recording: (number == with_recording).then_some(recording),
        })
        .collect();
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: shape.album,
            mb_id: Some(shape.release_group),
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
struct Tags {
    track: u32,
    title: &'static str,
    album: &'static str,
    artist: &'static str,
    recording: Option<&'static str>,
}

fn tag(path: &Path, tag_type: TagType, tags: Tags) {
    let mut tag = Tag::new(tag_type);
    tag.set_track(tags.track);
    tag.set_title(tags.title.to_owned());
    tag.set_album(tags.album.to_owned());
    tag.set_artist(tags.artist.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, tags.artist.to_owned());
    if let Some(recording) = tags.recording {
        tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_owned());
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, bytes).expect("write the stream");
}

// A constant-bitrate 320 kbps MP3 of silent frames, `length_ms` long.
fn mp3_320(path: &Path, length_ms: u64, tags: Tags) {
    let bytes = usize::try_from(length_ms * MP3_320_BYTES_PER_MS).expect("fits");
    let frame: Vec<u8> = MP3_320_HEADER
        .into_iter()
        .chain(std::iter::repeat_n(0, MP3_320_FRAME - MP3_320_HEADER.len()))
        .collect();
    write(path, &frame.repeat(bytes.div_ceil(MP3_320_FRAME)));
    tag(path, TagType::Id3v2, tags);
}

fn flac(path: &Path, length_ms: u64, tags: Tags) {
    let stream =
        cider_test_support::media_files::flac(Duration::from_millis(length_ms), 16, 44_100)
            .expect("flac stream");
    write(path, &stream);
    tag(path, TagType::VorbisComments, tags);
}

fn alac_image(path: &Path, tags: Tags) {
    let stream =
        cider_test_support::media_files::mp4_with_audio_track(Duration::from_millis(IMAGE_MS))
            .expect("mp4 stream");
    write(path, &stream);
    tag(path, TagType::Mp4Ilst, tags);
}

fn night_works_tags(track: u32, title: &'static str) -> Tags {
    Tags {
        track,
        title,
        album: NIGHT_WORKS.album,
        artist: NIGHT_WORKS.artist,
        recording: None,
    }
}

// "Night Works" as held: tracks 1 and 3-18 in "Night Works (2002)" but those of
// `without`, and track 2 held by a 4,223 s ALAC image tagged as track 2 in
// "Night Works"; answers the image's path. The held tracks are FLAC streams of
// their tracks' lengths.
async fn night_works_held(storage: &Storage, library: &Library, without: &[u16]) -> PathBuf {
    for (number, (title, length_ms)) in (1_u16..).zip(NIGHT_WORKS.tracks) {
        if number == 2 || without.contains(&number) {
            continue;
        }
        let held = library.path(&format!(
            "Layo & Bushwacka!/Night Works (2002)/{number:02} - {title}.flac"
        ));
        flac(
            &held,
            *length_ms,
            night_works_tags(u32::from(number), title),
        );
        track_files::record(storage, library.track(number), &held, QualityTier::Flac).await;
    }
    let image = library.path("Layo & Bushwacka!/Night Works/02 - Ladies And Gentlemen.m4a");
    alac_image(&image, night_works_tags(2, "Ladies And Gentlemen"));
    track_files::record(storage, library.track(2), &image, QualityTier::Flac).await;
    image
}

// The unrecorded "02 - Ladies and Gentlemen.mp3" beside the held tracks: 79 s,
// 320 kbps, carrying track 2's recording id.
fn night_works_pending(library: &Library, title: &'static str, length_ms: u64) -> PathBuf {
    let pending =
        library.path("Layo & Bushwacka!/Night Works (2002)/02 - Ladies and Gentlemen.mp3");
    mp3_320(
        &pending,
        length_ms,
        Tags {
            recording: Some(LADIES_AND_GENTLEMEN),
            ..night_works_tags(2, title)
        },
    );
    pending
}

async fn adopt(storage: &Storage, album: &Album, files: &[PathBuf]) {
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(album, files, at(5_000))
        .await
        .expect("adopt in place");
}

async fn rescan(storage: &Storage, album: &Album) -> AlbumRescanSummary {
    cider_import::rescan_album(storage, album.id, at(6_000))
        .await
        .expect("rescan")
}

async fn recorded_count(storage: &Storage, library: &Library) -> usize {
    let mut count = 0;
    for track in &library.tracks {
        count += track_files::recorded(storage, *track).await.len();
    }
    count
}

fn unrecorded(image: &Path, by: &Path) -> (String, String) {
    (
        "unrecorded".to_owned(),
        track_files::detail(&[("from", image), ("by", by)]),
    )
}

fn image_untouched(image: &Path) -> bool {
    std::fs::metadata(image).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

#[tokio::test]
async fn a_held_album_image_gives_its_track_to_the_file_of_the_tracks_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);

    adopt(&storage, &library.album, std::slice::from_ref(&pending)).await;

    assert_eq!(
        (
            vec![pending.display().to_string()],
            true,
            17,
            vec![unrecorded(&image, &pending)],
        ),
        (
            track_files::recorded(&storage, library.track(2)).await,
            image_untouched(&image),
            recorded_count(&storage, &library).await - 1,
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the 79 s file takes track 2, the image stays on disk unrecorded, the other 17 \
         tracks keep their files",
    );
}

#[tokio::test]
async fn a_rescan_gives_a_held_album_images_track_to_the_file_of_the_tracks_length_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);

    let first = rescan(&storage, &library.album).await;
    let second = rescan(&storage, &library.album).await;

    assert_eq!(
        (
            (1, 0),
            (0, 0),
            vec![pending.display().to_string()],
            true,
            vec![unrecorded(&image, &pending)],
        ),
        (
            (first.added, first.removed),
            (second.added, second.removed),
            track_files::recorded(&storage, library.track(2)).await,
            image_untouched(&image),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the rescan records the 79 s file on track 2 and drops the image's record, and a \
         later rescan leaves both as they are",
    );
}

#[tokio::test]
async fn the_boot_pass_never_records_a_dropped_image_again() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);
    rescan(&storage, &library.album).await;
    let file = storage
        .track_files()
        .by_track(library.track(2))
        .await
        .expect("files")
        .remove(0);
    std::fs::remove_file(&pending).expect("the file that took the track leaves the disk");
    storage
        .track_files()
        .delete_vanished(file.id, &file.path, library.track(2), at(7_000))
        .await
        .expect("retire it");

    let summary =
        cider_import::music::unrecorded::run(&storage, &AdoptionLock::default(), at(8_000)).await;

    assert_eq!(
        (0, Vec::<String>::new(), true),
        (
            summary.recorded,
            track_files::recorded(&storage, library.track(2)).await,
            image_untouched(&image),
        ),
        "track 2 misses a file again and its number and title name the image, which stays out",
    );
}

#[tokio::test]
async fn the_review_proof_counts_the_file_taking_a_held_images_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);
    let artist = storage
        .artists()
        .by_id(library.album.artist_id)
        .await
        .expect("artist read")
        .expect("artist");
    let tracks = storage
        .tracks()
        .by_album(library.album.id)
        .await
        .expect("tracks");
    let held = HeldFiles::read(&storage, &library.album, &tracks)
        .await
        .expect("held files");

    let unit = UnitFiles::read(std::slice::from_ref(&pending))
        .await
        .expect("unit files");

    assert_eq!(
        1,
        unit.landing_among(AlbumIdentity::of(&library.album, &artist), tracks, &held),
        "the folder's one file proves the album: it takes track 2 from the image",
    );
}

#[tokio::test]
async fn two_copies_of_the_tracks_length_settle_as_on_an_empty_track_over_an_image() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);
    let lossless =
        library.path("Layo & Bushwacka!/Night Works (2002)/02 - Ladies and Gentlemen.flac");
    flac(
        &lossless,
        PENDING_MS,
        Tags {
            recording: Some(LADIES_AND_GENTLEMEN),
            ..night_works_tags(2, "Ladies and Gentlemen")
        },
    );

    adopt(
        &storage,
        &library.album,
        &[pending.clone(), lossless.clone()],
    )
    .await;

    assert_eq!(
        (
            vec![lossless.display().to_string()],
            (false, true),
            vec![
                (
                    "removed_copy".to_owned(),
                    track_files::detail(&[("from", &pending), ("kept", &lossless)]),
                ),
                unrecorded(&image, &lossless),
            ],
        ),
        (
            track_files::recorded(&storage, library.track(2)).await,
            (pending.exists(), image_untouched(&image)),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the FLAC takes track 2, the MP3 is deleted as its copy, and the image stays on \
         disk unrecorded",
    );
}

#[tokio::test]
async fn a_loose_claim_never_takes_a_held_images_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending =
        library.path("Layo & Bushwacka!/Night Works (2002)/02 - Ladies and Gentlemen.mp3");
    mp3_320(
        &pending,
        PENDING_MS,
        night_works_tags(2, "Ladies and Gentlemen (Original Mix)"),
    );

    adopt(&storage, &library.album, std::slice::from_ref(&pending)).await;

    assert_eq!(
        (vec![image.display().to_string()], true, Vec::new()),
        (
            track_files::recorded(&storage, library.track(2)).await,
            pending.exists(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "a title read with a decoration set aside is no strict claim, so the image keeps \
         its track and the file stays unrecorded",
    );
}

#[tokio::test]
async fn a_strict_claim_off_the_tracks_length_never_takes_a_held_images_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", 81_100);

    adopt(&storage, &library.album, std::slice::from_ref(&pending)).await;

    assert_eq!(
        (vec![image.display().to_string()], true, Vec::new()),
        (
            track_files::recorded(&storage, library.track(2)).await,
            pending.exists(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "a file 2.2 s from the track's 78.9 s is not the track's length, so the image \
         keeps its track",
    );
}

#[tokio::test]
async fn a_held_file_twice_a_short_tracks_length_but_under_a_minute_longer_keeps_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    night_works_held(&storage, &library, &[9]).await;
    let held = library.path("Layo & Bushwacka!/Night Works/09 - Strike.mp3");
    mp3_320(&held, 40_000, night_works_tags(9, "Strike"));
    track_files::record(&storage, library.track(9), &held, QualityTier::Mp3_320).await;
    let strike = library.path("Layo & Bushwacka!/Night Works (2002)/09 - Strike.flac");
    flac(&strike, 7_493, night_works_tags(9, "Strike"));

    adopt(&storage, &library.album, std::slice::from_ref(&strike)).await;

    assert_eq!(
        (vec![held.display().to_string()], true),
        (
            track_files::recorded(&storage, library.track(9)).await,
            strike.exists()
        ),
        "a 40 s file on the 7.5 s 'Strike' is more than twice its length but only 32.5 s \
         longer: no image, so it keeps its track",
    );
}

#[tokio::test]
async fn a_held_longer_cut_under_twice_its_tracks_length_keeps_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &BRAVE_NU_WORLD).await;
    let tags = Tags {
        track: 7,
        title: "Strange Encounter",
        album: BRAVE_NU_WORLD.album,
        artist: BRAVE_NU_WORLD.artist,
        recording: Some(STRANGE_ENCOUNTER),
    };
    let longer = library.path("NuTone/Brave Nu World/07 - Strange Encounter.mp3");
    mp3_320(&longer, 369_032, tags);
    track_files::record(&storage, library.track(7), &longer, QualityTier::Mp3_320).await;
    let album_cut = library.path(
        "Nu-Tone/Brave Nu World (2005)/Nu-Tone - Brave Nu World - 07 - Strange Encounter.mp3",
    );
    mp3_320(&album_cut, 318_145, tags);

    adopt(&storage, &library.album, std::slice::from_ref(&album_cut)).await;

    assert_eq!(
        (vec![longer.display().to_string()], true, Vec::new()),
        (
            track_files::recorded(&storage, library.track(7)).await,
            album_cut.exists(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the 369 s cut on the 318 s track is another version, not an image, so it keeps \
         its track",
    );
}

#[tokio::test]
async fn a_landing_over_an_image_whose_row_changed_meanwhile_stays_unrecorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, &NIGHT_WORKS).await;
    let image = night_works_held(&storage, &library, &[]).await;
    let pending = night_works_pending(&library, "Ladies and Gentlemen", PENDING_MS);
    // The image row's delete matches nothing, as when the row changed after the read.
    sqlx::query(
        "CREATE TRIGGER keep_track_files BEFORE DELETE ON track_files
         BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("the trigger");

    adopt(&storage, &library.album, std::slice::from_ref(&pending)).await;

    assert_eq!(
        (vec![image.display().to_string()], true, Vec::new()),
        (
            track_files::recorded(&storage, library.track(2)).await,
            pending.exists(),
            track_files::settled_events(&storage, library.album.id).await,
        ),
        "the refused unit keeps the image recorded and leaves the file unrecorded",
    );
}
