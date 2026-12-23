#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use cider_core::MbId;
use cider_test_support::media_files;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile as _, TaggedFileExt as _};
use lofty::flac::FlacFile;
use lofty::id3::v2::Id3v2Tag;
use lofty::mpeg::MpegFile;
use lofty::ogg::VorbisComments;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor as _, TagExt as _};
use lofty::tag::{ItemKey, Tag, TagType};
use tempfile::TempDir;

use crate::audio_fixtures::{self, atom, minimal_m4a};
use crate::music::parse::read_tags;

use super::{
    RetagError, SourceRelease, TitleTags, same_payload, verify_audio_blocking,
    write_title_tags_blocking,
};

const RECORDING: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
const RELEASE_GROUP: &str = "dbb8eb62-553c-4c5a-9133-5a301816adbb";
const SOURCE_RELEASE_MARKS: [(&str, &str); 13] = [
    ("BARCODE", "5056391741133"),
    ("CATALOGNUMBER", "LEAF 012"),
    ("LABEL", "Leaf"),
    ("PUBLISHER", "Leaf"),
    ("RELEASECOUNTRY", "GB"),
    ("MEDIA", "CD"),
    ("RELEASETYPE", "album"),
    ("ORIGINALDATE", "2003-03-31"),
    ("RELEASEDATE", "2003-03-31"),
    ("SCRIPT", "Latn"),
    ("DISCSUBTITLE", "Bonus Disc"),
    ("DISCC", "2"),
    ("TRACKC", "6"),
];
const UNTOUCHED: [(&str, &str); 4] = [
    ("ISRC", "GBAAA0300001"),
    ("ACOUSTID_ID", "0b2b5d5e-2f6b-4f1a-9d1c-1f2e3d4c5b6a"),
    ("REPLAYGAIN_TRACK_GAIN", "-6.20 dB"),
    ("RELEASESTATUS", "official"),
];
const ID3V2_TOTALS: [(&str, &str); 4] = [
    ("TOTALTRACKS", "3"),
    ("DISCTOTAL", "01"),
    ("TOTALDISCS", "2"),
    ("TRACKTOTAL", "6"),
];

#[test]
fn title_tags_rewrite_names_and_keep_replaygain_and_art() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_with_extras(&dir);

    let rewritten = write_title_tags_blocking(&path, &title_tags()).expect("the retag");

    let tagged = lofty::read_from_path(&path).expect("read back");
    let tag = tagged.primary_tag().expect("vorbis comments");
    assert_eq!(
        (
            true,
            Some("The Six Million Names Of God"),
            Some("Blu Mar Ten"),
            Some(2),
            Some(12),
            Some(RELEASE_GROUP),
            Some("-6.20 dB"),
            Some("ripped from the original CD"),
            1,
        ),
        (
            rewritten,
            tag.album().as_deref(),
            tag.get_string(ItemKey::AlbumArtist),
            tag.track(),
            tag.track_total(),
            tag.get_string(ItemKey::MusicBrainzReleaseGroupId),
            tag.get_string(ItemKey::ReplayGainTrackGain),
            tag.comment().as_deref(),
            tag.pictures().len(),
        ),
        "the title's names are written and ReplayGain, the comment and the art stay",
    );
}

#[test]
fn matching_tags_are_not_rewritten() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_with_extras(&dir);
    write_title_tags_blocking(&path, &title_tags()).expect("the first retag");
    let before = std::fs::read(&path).expect("bytes");

    let rewritten = write_title_tags_blocking(&path, &title_tags()).expect("the second retag");

    assert_eq!(
        (false, before),
        (rewritten, std::fs::read(&path).expect("bytes")),
        "a file already carrying every name is left byte for byte",
    );
}

#[test]
fn a_retag_keeps_the_files_track_artist_and_title_unless_given() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_with_extras(&dir);

    write_title_tags_blocking(&path, &title_tags()).expect("the retag");

    let tagged = lofty::read_from_path(&path).expect("read back");
    let tag = tagged.primary_tag().expect("vorbis comments");
    assert_eq!(
        (
            Some("Camo & Krooked, TC"),
            Some("Sonic Bloom (Instrumental)")
        ),
        (tag.artist().as_deref(), tag.title().as_deref()),
        "the per-track credit and the file's own title are never replaced",
    );
}

#[tokio::test]
async fn an_mp3_retag_names_its_recording_and_stays_id3v2_3() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("02 - Sonic Bloom.mp3");
    std::fs::write(&path, media_files::bare_mp3()).expect("mp3");
    let mut tag = Id3v2Tag::new();
    tag.set_title("Sonic Bloom".to_owned());
    tag.save_to_path(&path, WriteOptions::default().use_id3v23(true))
        .expect("id3v2.3 tag");
    let tags = TitleTags {
        recording: Some(mbid(RECORDING)),
        title: Some("Sonic Bloom".to_owned()),
        ..title_tags()
    };

    write_title_tags_blocking(&path, &tags).expect("the retag");

    let read = read_tags(&path).await.expect("tags");
    assert_eq!(
        (
            Some(mbid(RECORDING)),
            Some("The Six Million Names Of God".to_owned()),
            3
        ),
        (
            read.recording_mbid,
            read.album_title,
            std::fs::read(&path).expect("bytes")[3],
        ),
        "the recording id reads back and the tag keeps its ID3v2.3 version",
    );
}

#[test]
fn an_mp4_retag_that_grows_its_ilst_keeps_every_chunk_offset_on_its_samples() {
    let dir = TempDir::new().expect("tempdir");
    let source = dir.path().join("02 - Sonic Bloom.m4a");
    let copy = dir.path().join("02 - Sonic Bloom.copy.m4a");
    let samples: [&[u8]; 3] = [b"first chunk", b"second chunk", b"third chunk"];
    std::fs::write(&source, minimal_m4a(&samples, true)).expect("m4a");
    std::fs::copy(&source, &copy).expect("copy");

    write_title_tags_blocking(&copy, &title_tags()).expect("the retag");

    let bytes = std::fs::read(&copy).expect("bytes");
    let at_offsets: Vec<&[u8]> = chunk_offsets(&bytes)
        .into_iter()
        .zip(samples)
        .map(|(offset, sample)| &bytes[offset..offset + sample.len()])
        .collect();
    assert_eq!(
        (true, samples.to_vec(), Ok(())),
        (
            std::fs::metadata(&source).expect("stat").len()
                < u64::try_from(bytes.len()).expect("len"),
            at_offsets,
            verify_audio_blocking(&source, &copy).map_err(|err| err.to_string()),
        ),
        "the grown moov shifted the media data and every stco entry with it",
    );
}

#[test]
fn an_mp4_write_that_leaves_its_chunk_offsets_behind_fails_the_audio_check() {
    let dir = TempDir::new().expect("tempdir");
    let source = dir.path().join("02 - Sonic Bloom.m4a");
    let copy = dir.path().join("02 - Sonic Bloom.copy.m4a");
    std::fs::write(
        &source,
        minimal_m4a(&[b"first chunk", b"second chunk"], false),
    )
    .expect("m4a");
    std::fs::copy(&source, &copy).expect("copy");

    write_title_tags_blocking(&copy, &title_tags()).expect("lofty writes the tags");

    assert!(
        matches!(
            verify_audio_blocking(&source, &copy),
            Err(RetagError::AudioChanged)
        ),
        "creating the udta atom moves the media data but not the stco entries, and the check refuses it",
    );
}

#[test]
fn a_retag_keeps_the_audio_of_each_format() {
    let dir = TempDir::new().expect("tempdir");
    let flac = flac_with_extras(&dir);
    let mp3 = dir.path().join("02.mp3");
    std::fs::write(&mp3, media_files::bare_mp3()).expect("mp3");
    let m4a = dir.path().join("02.m4a");
    std::fs::write(&m4a, minimal_m4a(&[b"only chunk"], true)).expect("m4a");

    let verdicts: Vec<Result<(), String>> = [flac, mp3, m4a]
        .iter()
        .map(|source| {
            let copy = source.with_extension("copy");
            std::fs::copy(source, &copy).expect("copy");
            write_title_tags_blocking(&copy, &title_tags()).expect("the retag");
            verify_audio_blocking(source, &copy).map_err(|err| format!("{err:?}"))
        })
        .collect();

    assert_eq!(
        vec![Ok(()), Ok(()), Ok(())],
        verdicts,
        "a retagged copy's audio is its source's"
    );
}

#[test]
fn a_changed_audio_byte_fails_the_audio_check() {
    let dir = TempDir::new().expect("tempdir");
    let source = flac_with_extras(&dir);
    let copy = dir.path().join("copy.flac");
    let mut bytes = std::fs::read(&source).expect("bytes");
    *bytes.last_mut().expect("audio") ^= 0x01;
    std::fs::write(&copy, bytes).expect("copy");

    assert!(
        matches!(
            verify_audio_blocking(&source, &copy),
            Err(RetagError::AudioChanged)
        ),
        "one flipped audio byte is caught",
    );
}

#[test]
fn a_64_bit_atom_size_near_the_top_of_u64_fails_the_check() {
    let atom = [
        1_u32.to_be_bytes().as_slice(),
        b"mdat",
        &(u64::MAX - 3).to_be_bytes(),
        b"audio",
    ]
    .concat();

    assert!(
        refused_as_mp4(&atom),
        "a size whose end would wrap is refused, never walked",
    );
}

#[test]
fn a_zero_length_atom_fails_the_check() {
    let atom = [
        1_u32.to_be_bytes().as_slice(),
        b"free",
        &0_u64.to_be_bytes(),
        &atom(b"mdat", b"audio"),
    ]
    .concat();

    assert!(
        refused_as_mp4(&atom),
        "an atom shorter than its own header would stall the walk and is refused",
    );
}

#[test]
fn an_atom_running_past_the_file_end_fails_the_check() {
    let atom = [1_000_u32.to_be_bytes().as_slice(), b"mdat", b"audio"].concat();

    assert!(
        refused_as_mp4(&atom),
        "a size past the end of the file is refused",
    );
}

#[test]
fn a_flac_block_running_past_the_file_end_fails_the_check() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("01.flac");
    std::fs::write(&path, b"fLaC\x80\xFF\xFF\xFFfar too short").expect("flac");

    assert!(
        matches!(
            verify_audio_blocking(&path, &path),
            Err(RetagError::AudioChanged)
        ),
        "a metadata block longer than the file is refused",
    );
}

#[test]
fn an_ogg_file_is_not_retagged() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("01.ogg");
    std::fs::write(&path, b"OggS\0\x02 not really an ogg stream").expect("ogg");

    assert!(
        matches!(
            write_title_tags_blocking(&path, &title_tags()),
            Err(RetagError::Unsupported | RetagError::Audio(_))
        ),
        "a format whose audio cider cannot check is refused",
    );
}

#[test]
fn an_item_retag_removes_its_source_releases_marks_from_a_flac() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_commented(
        &dir,
        &[SOURCE_RELEASE_MARKS.as_slice(), &UNTOUCHED].concat(),
    );

    let rewritten = write_title_tags_blocking(&path, &item_tags()).expect("the retag");

    let keys = vorbis_keys(&path);
    assert_eq!(
        (true, Vec::<&str>::new(), names(&UNTOUCHED)),
        (
            rewritten,
            held_of(&keys, &SOURCE_RELEASE_MARKS),
            held_of(&keys, &UNTOUCHED)
        ),
        "the other release's barcode, label, country, media, type, dates, script, disc \
             subtitle and totals go; ISRC, AcoustID, ReplayGain and unmapped keys stay",
    );
}

#[test]
fn an_item_retag_removes_its_source_releases_marks_from_an_mp3_of_either_id3v2_version() {
    let dir = TempDir::new().expect("tempdir");
    let mut read_back = Vec::new();
    for (name, v2_3) in [("v24.mp3", false), ("v23.mp3", true)] {
        let path = dir.path().join(name);
        std::fs::write(&path, media_files::bare_mp3()).expect("mp3");
        let mut generic = Tag::new(TagType::Id3v2);
        generic.set_title("Cherrybomb".to_owned());
        for (key, value) in [
            (ItemKey::Barcode, "5056391741133"),
            (ItemKey::CatalogNumber, "LEAF 012"),
            (ItemKey::Publisher, "Leaf"),
            (ItemKey::ReleaseCountry, "GB"),
            (ItemKey::OriginalMediaType, "CD"),
            (ItemKey::MusicBrainzReleaseType, "album"),
            (ItemKey::Isrc, "GBAAA0300001"),
            (ItemKey::AcoustId, "0b2b5d5e-2f6b-4f1a-9d1c-1f2e3d4c5b6a"),
        ] {
            generic.insert_text(key, value.to_owned());
        }
        let mut tag = Id3v2Tag::from(generic);
        for (description, total) in ID3V2_TOTALS {
            tag.insert_user_text(description.to_owned(), total.to_owned());
        }
        tag.save_to_path(&path, WriteOptions::default().use_id3v23(v2_3))
            .expect("id3v2 tag");

        write_title_tags_blocking(&path, &item_tags()).expect("the retag");

        let held = id3v2_of(&path);
        let generic = Tag::from(held.clone());
        read_back.push((
            std::fs::read(&path).expect("bytes")[3],
            [
                ItemKey::Barcode,
                ItemKey::CatalogNumber,
                ItemKey::Publisher,
                ItemKey::Label,
                ItemKey::ReleaseCountry,
                ItemKey::OriginalMediaType,
                ItemKey::MusicBrainzReleaseType,
            ]
            .into_iter()
            .filter(|key| generic.get(*key).is_some())
            .collect::<Vec<ItemKey>>(),
            ID3V2_TOTALS
                .iter()
                .filter(|(description, _)| held.get_user_text(description).is_some())
                .count(),
            (
                generic.get_string(ItemKey::Isrc).is_some(),
                generic.get_string(ItemKey::AcoustId).is_some(),
            ),
        ));
    }

    assert_eq!(
        vec![
            (4, Vec::new(), 0, (true, true)),
            (3, Vec::new(), 0, (true, true)),
        ],
        read_back,
        "the other release's frames and the TXXX totals go, ISRC and AcoustID stay, and \
             each tag keeps its ID3v2 version",
    );
}

#[test]
fn an_item_retag_removes_its_source_releases_marks_from_an_mp4() {
    let dir = TempDir::new().expect("tempdir");
    let source = dir.path().join("03 - Cherrybomb.m4a");
    std::fs::write(&source, minimal_m4a(&[b"only chunk"], true)).expect("m4a");
    let mut generic = Tag::new(TagType::Mp4Ilst);
    for (key, value) in [
        (ItemKey::Barcode, "5056391741133"),
        (ItemKey::CatalogNumber, "LEAF 012"),
        (ItemKey::Label, "Leaf"),
        (ItemKey::ReleaseCountry, "GB"),
        (ItemKey::OriginalMediaType, "CD"),
        (ItemKey::MusicBrainzReleaseType, "album"),
        (ItemKey::Isrc, "GBAAA0300001"),
    ] {
        generic.insert_text(key, value.to_owned());
    }
    generic
        .save_to_path(&source, WriteOptions::default())
        .expect("mp4 tags");
    let copy = dir.path().join("03 - Cherrybomb.copy.m4a");
    std::fs::copy(&source, &copy).expect("copy");

    write_title_tags_blocking(&copy, &item_tags()).expect("the retag");

    let tagged = lofty::read_from_path(&copy).expect("read back");
    let tag = tagged.primary_tag().expect("ilst");
    assert_eq!(
        (Vec::<ItemKey>::new(), true, Ok(())),
        (
            [
                ItemKey::Barcode,
                ItemKey::CatalogNumber,
                ItemKey::Label,
                ItemKey::ReleaseCountry,
                ItemKey::OriginalMediaType,
                ItemKey::MusicBrainzReleaseType,
            ]
            .into_iter()
            .filter(|key| tag.get(*key).is_some())
            .collect::<Vec<ItemKey>>(),
            tag.get_string(ItemKey::Isrc).is_some(),
            verify_audio_blocking(&source, &copy).map_err(|err| err.to_string()),
        ),
        "the other release's atoms go, the ISRC stays and the audio is the source's",
    );
}

#[test]
fn an_album_retag_keeps_its_release_marks_and_drops_foreign_totals() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_commented(&dir, &SOURCE_RELEASE_MARKS);

    write_title_tags_blocking(&path, &title_tags()).expect("the retag");

    let keys = vorbis_keys(&path);
    let totals = [("DISCC", ""), ("TRACKC", "")];
    let release_marks: Vec<(&str, &str)> = SOURCE_RELEASE_MARKS
        .into_iter()
        .filter(|mark| !totals.iter().any(|total| total.0 == mark.0))
        .collect();
    assert_eq!(
        (
            names(&release_marks),
            Vec::<&str>::new(),
            Some("12".to_owned())
        ),
        (
            held_of(&keys, &release_marks),
            held_of(&keys, &totals),
            vorbis_comment(&path, "TRACKTOTAL"),
        ),
        "a file of the album's own release keeps its release's marks, and the totals \
             cider writes are its only totals",
    );
}

#[test]
fn a_retag_of_a_file_already_clean_rewrites_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_commented(
        &dir,
        &[SOURCE_RELEASE_MARKS.as_slice(), &UNTOUCHED].concat(),
    );
    write_title_tags_blocking(&path, &item_tags()).expect("the first retag");
    let before = std::fs::read(&path).expect("bytes");

    let rewritten = write_title_tags_blocking(&path, &item_tags()).expect("the second retag");

    assert_eq!(
        (false, before),
        (rewritten, std::fs::read(&path).expect("bytes")),
        "a file holding no other release's marks and no other totals is left byte for byte",
    );
}

#[test]
fn a_retag_dropping_a_disc_count_keeps_every_other_comment_s_value_order() {
    let dir = TempDir::new().expect("tempdir");
    let path = flac_commented(
        &dir,
        &[
            ("AB:MOOD", "Dark"),
            ("AB:MOOD", "Calm"),
            ("TITLE", "Track"),
            ("DISCC", "2"),
        ],
    );

    write_title_tags_blocking(&path, &title_tags()).expect("the retag");

    let moods: Vec<String> = vorbis_comments_of(&path)
        .items()
        .filter(|(key, _value)| key.eq_ignore_ascii_case("AB:MOOD"))
        .map(|(_key, value)| value.to_owned())
        .collect();
    assert_eq!(
        vec!["Dark".to_owned(), "Calm".to_owned()],
        moods,
        "removing DISCC must not reorder the file's other comments",
    );
}

fn title_tags() -> TitleTags {
    TitleTags {
        title: None,
        album: "The Six Million Names Of God".to_owned(),
        album_artist: "Blu Mar Ten".to_owned(),
        disc: 1,
        disc_total: 1,
        track: 2,
        track_total: 12,
        year: Some(2003),
        recording: None,
        release_group: Some(mbid(RELEASE_GROUP)),
        release: None,
        album_artist_id: None,
        source_release: SourceRelease::Kept,
    }
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("a valid mbid")
}

#[tokio::test]
async fn only_a_file_holding_audio_shares_its_payload_with_another() {
    let dir = TempDir::new().expect("tempdir");
    let tagged = |name: &str, stream: &[u8], title: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, stream).expect("flac");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_title(title.to_owned());
        tag.insert_text(ItemKey::MusicBrainzRecordingId, RECORDING.to_owned());
        tag.save_to_path(&path, WriteOptions::default())
            .expect("flac tags");
        path
    };
    let frameless = &audio_fixtures::flac_stream()[..42];
    let other_audio = [frameless, b"\xFF\xF8 other audio frames".as_slice()].concat();
    let held = tagged("held.flac", &audio_fixtures::flac_stream(), "Live at 2:37");
    let retagged = tagged("copy.flac", &audio_fixtures::flac_stream(), "Live at 2-37");
    let other = tagged("other.flac", &other_audio, "Live at 2:37");
    let empty_held = tagged("empty-held.flac", frameless, "Live at 2:37");
    let empty_copy = tagged("empty-copy.flac", frameless, "Live at 2-37");

    let mut shared = Vec::new();
    for (copy, of) in [
        (&retagged, &held),
        (&other, &held),
        (&empty_copy, &empty_held),
    ] {
        shared.push(same_payload(copy, of).await.expect("the comparison"));
    }

    assert_eq!(
        vec![true, false, false],
        shared,
        "a copy holds the held file's audio under other tags; other frames do not, and two \
             streams holding no audio share no content",
    );
}

// An MP4 of `ftyp` and `atoms`, checked against itself: a layout the walk
// refuses fails the check even between identical files.
fn refused_as_mp4(atoms: &[u8]) -> bool {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("01.m4a");
    let ftyp = atom(b"ftyp", b"M4A \0\0\0\0M4A isom");
    std::fs::write(&path, [ftyp.as_slice(), atoms].concat()).expect("m4a");
    matches!(
        verify_audio_blocking(&path, &path),
        Err(RetagError::AudioChanged)
    )
}

fn flac_with_extras(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("02 - Sonic Bloom.flac");
    std::fs::write(&path, audio_fixtures::flac_stream()).expect("flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_title("Sonic Bloom (Instrumental)".to_owned());
    tag.set_artist("Camo & Krooked, TC".to_owned());
    tag.set_album("Old Folder Name".to_owned());
    tag.set_comment("ripped from the original CD".to_owned());
    tag.insert_text(ItemKey::ReplayGainTrackGain, "-6.20 dB".to_owned());
    tag.push_picture(
        Picture::unchecked(b"\x89PNG art".to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build(),
    );
    tag.save_to_path(&path, WriteOptions::default())
        .expect("flac tags");
    path
}

fn chunk_offsets(bytes: &[u8]) -> Vec<usize> {
    let path = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stco"];
    let stco = path
        .iter()
        .try_fold(0..bytes.len(), |within, kind| child(bytes, within, *kind))
        .expect("an stco atom");
    let body = &bytes[stco.start + 8..stco.end];
    body[8..]
        .chunks(4)
        .map(|entry| {
            usize::try_from(u32::from_be_bytes(entry.try_into().expect("4 bytes"))).expect("offset")
        })
        .collect()
}

fn child(bytes: &[u8], within: Range<usize>, kind: &[u8]) -> Option<Range<usize>> {
    let mut at = if within.start == 0 {
        0
    } else {
        within.start + 8
    };
    while at + 8 <= within.end {
        let size = usize::try_from(u32::from_be_bytes(bytes[at..at + 4].try_into().ok()?)).ok()?;
        if &bytes[at + 4..at + 8] == kind {
            return Some(at..at + size);
        }
        at += size.max(8);
    }
    None
}

fn item_tags() -> TitleTags {
    TitleTags {
        source_release: SourceRelease::Dropped { compilation: false },
        ..title_tags()
    }
}

fn flac_commented(dir: &TempDir, comments: &[(&str, &str)]) -> PathBuf {
    let path = dir.path().join("03 - Cherrybomb.flac");
    std::fs::write(&path, audio_fixtures::flac_stream()).expect("flac");
    let mut tag = VorbisComments::default();
    for (key, value) in comments {
        tag.push((*key).to_owned(), (*value).to_owned());
    }
    tag.save_to_path(&path, WriteOptions::default())
        .expect("flac tags");
    path
}

fn vorbis_comments_of(path: &Path) -> VorbisComments {
    let mut file = std::fs::File::open(path).expect("open");
    FlacFile::read_from(&mut file, ParseOptions::new())
        .expect("flac")
        .vorbis_comments()
        .cloned()
        .unwrap_or_default()
}

fn vorbis_keys(path: &Path) -> BTreeSet<String> {
    vorbis_comments_of(path)
        .items()
        .map(|(key, _value)| key.to_ascii_uppercase())
        .collect()
}

fn vorbis_comment(path: &Path, key: &str) -> Option<String> {
    vorbis_comments_of(path).get(key).map(str::to_owned)
}

fn id3v2_of(path: &Path) -> Id3v2Tag {
    let mut file = std::fs::File::open(path).expect("open");
    MpegFile::read_from(&mut file, ParseOptions::new())
        .expect("mpeg")
        .id3v2()
        .cloned()
        .expect("an id3v2 tag")
}

fn names<'mark>(marks: &[(&'mark str, &str)]) -> Vec<&'mark str> {
    marks.iter().map(|(key, _value)| *key).collect()
}

fn held_of<'mark>(keys: &BTreeSet<String>, marks: &[(&'mark str, &str)]) -> Vec<&'mark str> {
    names(marks)
        .into_iter()
        .filter(|key| keys.contains(*key))
        .collect()
}
