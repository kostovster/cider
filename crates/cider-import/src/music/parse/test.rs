use std::path::Path;
use std::time::{Duration, Instant};

use cider_core::{MbId, QualityTier, Track};
use cider_test_support::media_files;
use lofty::file::FileType;

use super::{
    FilePlacement, FileSlot, MAX_TAG_BYTES, MusicTags, audio_tier, disc_from_folder, name_title,
    parse_track_filename, read_tags, read_tags_and_size, stream_length,
};

#[tokio::test]
async fn an_untagged_flac_classifies_as_flac() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("01 Untagged.flac");
    std::fs::write(&path, media_files::bare_flac()).expect("write minimal flac");

    let tags = read_tags(&path).await.expect("read");

    assert_eq!(
        MusicTags {
            quality: Some(QualityTier::Flac),
            audio: tags.audio,
            ..MusicTags::default()
        },
        tags,
        "the stream format classifies a file that carries no tag",
    );
}

#[tokio::test]
async fn an_untagged_file_keeps_its_stream_length() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("10 - Jazz Potato.flac");
    let flac = media_files::flac(Duration::from_secs(365), 16, 44_100).expect("a FLAC stream");
    std::fs::write(&path, flac).expect("write the flac");

    let tags = read_tags(&path).await.expect("read");

    assert_eq!(
        MusicTags {
            duration: Some(Duration::from_secs(365)),
            quality: Some(QualityTier::Flac),
            audio: tags.audio,
            ..MusicTags::default()
        },
        tags,
        "the length the stream states is read though the file carries no tag",
    );
}

#[tokio::test]
async fn a_file_reports_its_streams_bit_depth_and_sample_rate() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("01 Untagged.flac");
    let flac = media_files::flac(Duration::from_secs(1), 24, 44_100).expect("a FLAC stream");
    std::fs::write(&path, flac).expect("write the flac");

    let audio = read_tags(&path).await.expect("read").audio;

    assert_eq!(
        (Some(24), Some(44_100)),
        (
            audio.and_then(|audio| audio.bit_depth),
            audio.and_then(|audio| audio.sample_rate_hz),
        ),
        "the STREAMINFO block's 24 bits at 44.1 kHz are read",
    );
}

// A tagged FLAC whose STREAMINFO declares `samples` at 44.1 kHz.
fn tagged_flac_of(path: &Path, samples: u64) {
    use lofty::config::WriteOptions;
    use lofty::prelude::{Accessor as _, TagExt as _};
    use lofty::tag::{Tag, TagType};
    let mut flac = media_files::bare_flac();
    let packed: u64 = (44_100 << 44) | (1 << 41) | (15 << 36) | samples;
    flac[18..26].copy_from_slice(&packed.to_be_bytes());
    std::fs::write(path, flac).expect("write flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_title("Circles".to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save flac tags");
}

#[tokio::test]
async fn a_zero_length_stream_declares_no_length() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("05 Circles.flac");
    tagged_flac_of(&path, 0);

    let tags = read_tags(&path).await.expect("read");

    assert_eq!(Some("Circles"), tags.title.as_deref(), "the file is tagged");
    assert_eq!(None, tags.duration, "a zero length is unknown, never 0 ms");
}

#[tokio::test]
async fn a_stream_length_off_the_millisecond_agrees_with_its_track_as_whole_milliseconds() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("05 Circles.flac");
    // 8,026,240 samples at 44.1 kHz run 182,000.907 ms.
    tagged_flac_of(&path, 8_026_240);
    let track = Track {
        id: 7,
        album_id: 1,
        mb_id: None,
        disc_number: 1,
        track_number: 5,
        title: "Circles".to_owned(),
        duration_ms: Some(180_000),
    };

    let tags = read_tags(&path).await.expect("read");

    assert_eq!(
        Some(Duration::from_secs(182)),
        tags.duration,
        "182,000.907 ms reads as 182,000 ms"
    );
    assert_eq!(
        Some(true),
        crate::music::matching::length_matches(tags.duration, &track),
        "2000 ms apart in whole milliseconds, though 2000.907 ms in samples",
    );
}

#[test]
fn a_declared_length_is_cut_to_the_whole_millisecond() {
    assert_eq!(
        Some(Duration::from_secs(182)),
        stream_length(Duration::from_micros(182_000_900)),
        "182,000.9 ms is cut to 182,000 ms"
    );
    assert_eq!(
        None,
        stream_length(Duration::ZERO),
        "a zero length is unknown"
    );
    assert_eq!(
        None,
        stream_length(Duration::from_micros(999)),
        "so is one under a millisecond"
    );
}

#[tokio::test]
async fn a_128_kbps_mp3_classifies_below_mp3_320() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("01 Untagged.mp3");
    std::fs::write(&path, media_files::bare_mp3()).expect("write minimal mp3");

    assert_eq!(
        Some(QualityTier::Mp3_V0),
        read_tags(&path).await.expect("read").quality,
        "an MPEG stream under 320 kbps is never recorded as 320",
    );
}

// An ID3v2.4 tag holding each `(id, text)` frame as UTF-8 text.
fn id3v24(frames: &[(&str, &[u8])]) -> Vec<u8> {
    let synchsafe = |len: usize| {
        let len = u32::try_from(len).expect("a short tag");
        [21, 14, 7, 0].map(|shift| u8::try_from((len >> shift) & 0x7f).expect("seven bits"))
    };
    let body: Vec<u8> = frames
        .iter()
        .flat_map(|(id, text)| {
            let content = [&[3_u8][..], text].concat();
            [id.as_bytes(), &synchsafe(content.len()), &[0, 0], &content].concat()
        })
        .collect();
    [b"ID3".as_slice(), &[4, 0, 0], &synchsafe(body.len()), &body].concat()
}

#[tokio::test]
async fn an_mp3_whose_date_tag_does_not_parse_still_reads() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let tag = id3v24(&[("TIT2", b"Rising"), ("TDRC", b"2019\x002019")]);
    let whole = dir.path().join("01 Rising.mp3");
    let stream = media_files::mp3(Duration::from_secs(200), 320, 0).expect("an MP3 stream");
    std::fs::write(&whole, [tag.as_slice(), &stream].concat()).expect("write the mp3");
    let cut = dir.path().join("02 Rising.mp3");
    std::fs::write(&cut, &tag).expect("write the tag alone");

    let whole_tags = read_tags(&whole).await.expect("read");
    let cut_tags = read_tags(&cut).await.expect("read");

    assert_eq!(
        (
            true,
            MusicTags {
                title: Some("Rising".to_owned()),
                quality: Some(QualityTier::Mp3_320),
                duration: whole_tags.duration,
                audio: whole_tags.audio,
                ..MusicTags::default()
            },
            MusicTags::default(),
        ),
        (whole_tags.duration.is_some(), whole_tags, cut_tags),
        "a date tag holding the year twice drops only that tag, while a tag with no stream \
             after it still reads as nothing",
    );
}

#[tokio::test]
async fn read_tags_reads_the_files_release_group() {
    use lofty::config::WriteOptions;
    use lofty::prelude::TagExt as _;
    use lofty::tag::{ItemKey, Tag, TagType};
    const RELEASE_GROUP: &str = "dbb8eb62-553c-4c5a-9133-5a301816adbb";
    let dir = tempfile::TempDir::new().expect("tempdir");
    let tagged = dir.path().join("01 Turn It Up.flac");
    let untagged = dir.path().join("02 Untagged.flac");
    std::fs::write(&tagged, media_files::bare_flac()).expect("write minimal flac");
    std::fs::write(&untagged, media_files::bare_flac()).expect("write minimal flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.insert_text(ItemKey::MusicBrainzReleaseGroupId, RELEASE_GROUP.to_owned());
    tag.save_to_path(&tagged, WriteOptions::default())
        .expect("save flac tags");

    assert_eq!(
        (
            Some(MbId::try_from(RELEASE_GROUP).expect("a valid mbid")),
            None
        ),
        (
            read_tags(&tagged)
                .await
                .expect("the tagged file's tags read")
                .album_release_group_mbid,
            read_tags(&untagged)
                .await
                .expect("the untagged file's tags read")
                .album_release_group_mbid,
        ),
        "the tagged file names its release group and the untagged one none",
    );
}

#[tokio::test]
async fn read_tags_reads_the_musicbrainz_release_id() {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::Id3v2Tag;
    use lofty::prelude::TagExt as _;
    use lofty::tag::{ItemKey, Tag, TagType};
    const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
    let dir = tempfile::TempDir::new().expect("a temp dir is created");
    let flac = dir.path().join("01 Devil.flac");
    let mp3 = dir.path().join("02 Devil.mp3");
    let m4a = dir.path().join("03 Devil.m4a");
    std::fs::write(&flac, media_files::bare_flac()).expect("the flac container is written");
    std::fs::write(&mp3, media_files::bare_mp3()).expect("the mp3 frames are written");
    std::fs::write(&m4a, media_files::SILENT_M4A).expect("the m4a container is written");
    for (path, tag_type) in [(&flac, TagType::VorbisComments), (&m4a, TagType::Mp4Ilst)] {
        let mut tag = Tag::new(tag_type);
        tag.insert_text(ItemKey::MusicBrainzReleaseId, RELEASE.to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("the release tag is saved");
    }
    let mut id3 = Id3v2Tag::new();
    id3.insert_user_text("MusicBrainz Album Id".to_owned(), RELEASE.to_owned());
    id3.save_to_path(&mp3, WriteOptions::default())
        .expect("the TXXX frame is saved");

    let mut read = Vec::new();
    for path in [&flac, &mp3, &m4a] {
        read.push(read_tags(path).await.expect("the tags read").release_mbid);
    }

    assert_eq!(
        vec![Some(MbId::try_from(RELEASE).expect("a valid mbid")); 3],
        read,
        "the Vorbis MUSICBRAINZ_ALBUMID, the ID3 TXXX \"MusicBrainz Album Id\" and the MP4 \
             \"----:com.apple.iTunes:MusicBrainz Album Id\" each name the release",
    );
}

#[tokio::test]
async fn read_tags_reads_the_recording_id_an_mp3_names_in_a_txxx_frame() {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::Id3v2Tag;
    use lofty::prelude::TagExt as _;
    const RECORDING: &str = "e2bf4b7b-0633-4b3d-ba0b-9b515b167c10";
    let dir = tempfile::TempDir::new().expect("a temp dir is created");
    let mp3 = dir.path().join("02 Lucy's Talking.mp3");
    std::fs::write(&mp3, media_files::bare_mp3()).expect("the mp3 frames are written");
    let mut id3 = Id3v2Tag::new();
    id3.insert_user_text("MusicBrainz Recording Id".to_owned(), RECORDING.to_owned());
    id3.save_to_path(&mp3, WriteOptions::default())
        .expect("the TXXX frame is saved");

    let read = read_tags(&mp3).await.expect("the tags read").recording_mbid;

    assert_eq!(
        Some(MbId::try_from(RECORDING).expect("a valid mbid")),
        read,
        "the ID3 TXXX \"MusicBrainz Recording Id\" names the file's recording",
    );
}

#[test]
fn each_audio_format_takes_the_tier_the_scorer_gives_its_codec() {
    const LOSSLESS_BIT_DEPTH: Option<u8> = Some(16);
    assert_eq!(
        [
            QualityTier::Flac,
            QualityTier::Flac,
            QualityTier::AudioOther,
            QualityTier::AudioOther,
            QualityTier::AudioOther,
            QualityTier::Flac,
            QualityTier::Aac_256,
            QualityTier::Aac_256,
            QualityTier::Mp3_320,
            QualityTier::Mp3_320,
            QualityTier::Mp3_V0,
            QualityTier::Mp3_V0,
            QualityTier::Vorbis_High,
            QualityTier::Vorbis_High,
            QualityTier::AudioOther,
            QualityTier::AudioOther,
        ],
        [
            (FileType::Flac, LOSSLESS_BIT_DEPTH, None),
            (FileType::Wav, LOSSLESS_BIT_DEPTH, None),
            (FileType::Aiff, LOSSLESS_BIT_DEPTH, None),
            (FileType::Ape, LOSSLESS_BIT_DEPTH, None),
            (FileType::WavPack, LOSSLESS_BIT_DEPTH, None),
            (FileType::Mp4, LOSSLESS_BIT_DEPTH, None),
            (FileType::Mp4, None, None),
            (FileType::Aac, None, None),
            (FileType::Mpeg, None, Some(320)),
            (FileType::Mpeg, None, Some(319)),
            (FileType::Mpeg, None, Some(245)),
            (FileType::Mpeg, None, None),
            (FileType::Vorbis, None, None),
            (FileType::Opus, None, None),
            (FileType::Mpc, None, None),
            (FileType::Speex, None, None),
        ]
        .map(|(file_type, bit_depth, bitrate)| audio_tier(file_type, bit_depth, bitrate)),
        "FLAC, WAV and an MP4 declaring a bit depth (ALAC) are Flac, an MP4 without one \
             is AAC, an MPEG stream at 320 kbps (or truncated a kbps under) is Mp3_320 and \
             any other is Mp3_V0, and a format cider does not import is AudioOther",
    );
}

// The rescan ignores such a file (it tags no better than it stats, so it matches nothing); erroring here would abort the whole rescan, after its prunes had already been committed.
#[tokio::test]
async fn an_unstattable_file_reports_no_size_rather_than_failing() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let vanished = dir.path().join("gone.flac");

    let facts = read_tags_and_size(&vanished)
        .await
        .expect("a failed stat is not an error");

    assert_eq!(None, facts.size_bytes, "an unstattable file has no size");
    assert_eq!(
        MusicTags::default(),
        facts.tags,
        "an unreadable file also reads no tags",
    );
}

// An oversized tag costs bounded memory for as long as its download takes to resolve.
#[tokio::test]
async fn read_tags_reads_every_genre_text_an_id3_number_by_its_name() {
    use lofty::config::WriteOptions;
    use lofty::prelude::TagExt as _;
    use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};
    let dir = tempfile::TempDir::new().expect("tempdir");
    let stream = media_files::mp3(Duration::from_secs(200), 320, 0).expect("an MP3 stream");
    let flac = dir.path().join("01 Two Values.flac");
    std::fs::write(&flac, media_files::bare_flac()).expect("write minimal flac");
    let mut tag = Tag::new(TagType::VorbisComments);
    for genre in ["Trip Hop", "Electronic; Downtempo"] {
        tag.push(TagItem::new(
            ItemKey::Genre,
            ItemValue::Text(genre.to_owned()),
        ));
    }
    tag.save_to_path(&flac, WriteOptions::default())
        .expect("save flac tags");

    let mut read = vec![read_tags(&flac).await.expect("read").genres];
    for (name, frame) in [
        ("02 Number.mp3", b"(17)".as_slice()),
        ("03 Two Numbers.mp3", b"(17)(8)"),
        ("04 Values.mp3", b"House\x0027"),
        ("05 Text.mp3", b"Deep House"),
    ] {
        let mp3 = dir.path().join(name);
        std::fs::write(
            &mp3,
            [id3v24(&[("TCON", frame)]).as_slice(), &stream].concat(),
        )
        .expect("write the mp3");
        read.push(read_tags(&mp3).await.expect("read").genres);
    }

    assert_eq!(
        vec![
            vec!["Trip Hop", "Electronic; Downtempo"],
            vec!["Rock"],
            vec!["Rock", "Jazz"],
            vec!["House", "Trip-Hop"],
            vec!["Deep House"],
        ],
        read,
    );
}

#[tokio::test]
async fn oversized_tag_strings_are_kept_only_to_the_byte_cap() {
    use lofty::config::WriteOptions;
    use lofty::prelude::{Accessor as _, TagExt as _};
    use lofty::tag::{ItemKey, Tag, TagType};
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("01 Huge.flac");
    // lofty tags only a real container.
    std::fs::write(&path, media_files::bare_flac()).expect("write minimal flac");
    let huge = format!("a{}", "\u{e9}".repeat(1_000));
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(1);
    tag.set_title(huge.clone());
    tag.set_artist(huge.clone());
    tag.set_album(huge.clone());
    tag.insert_text(ItemKey::AlbumArtist, huge.clone());
    tag.save_to_path(&path, WriteOptions::default())
        .expect("save flac tags");

    let facts = read_tags_and_size(&path).await.expect("read");

    let kept = format!("a{}", "\u{e9}".repeat((MAX_TAG_BYTES - 2) / 2));
    assert_eq!(
        MAX_TAG_BYTES - 1,
        kept.len(),
        "the cut backs off a split character"
    );
    assert_eq!(
        MusicTags {
            track: Some(1),
            title: Some(kept.clone()),
            artist: Some(kept.clone()),
            album_title: Some(kept.clone()),
            album_artist: Some(kept),
            quality: Some(QualityTier::Flac),
            audio: facts.tags.audio,
            ..MusicTags::default()
        },
        facts.tags,
        "every tag string is cut to the byte cap",
    );
}

#[tokio::test]
async fn a_readable_file_reports_its_byte_size() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("track.flac");
    std::fs::write(&path, b"not really flac").expect("write fixture");

    let facts = read_tags_and_size(&path).await.expect("read");

    assert_eq!(Some(15), facts.size_bytes, "the file's real byte length");
    assert_eq!(
        MusicTags::default(),
        facts.tags,
        "a non-audio payload carries no tags, which is not an error",
    );
}

// The readings of `stem` as `(disc, track, leads)` triples.
fn readings(stem: &str) -> Vec<(Option<u16>, u16, bool)> {
    parse_track_filename(stem)
        .into_iter()
        .map(|reading| (reading.disc, reading.track, reading.leads))
        .collect()
}

#[test]
fn bare_leading_track_number() {
    assert_eq!(vec![(None, 6, true)], readings("06 Karma Police"));
    assert_eq!(vec![(None, 6, true)], readings("06 - Karma Police"));
    assert_eq!(vec![(None, 12, true)], readings("12.Exit Music"));
    assert_eq!(vec![(None, 3, true)], readings("[03] Glass Onion"));
}

#[test]
fn explicit_disc_track_pair() {
    assert_eq!(vec![(Some(1), 6, true)], readings("1-06 Karma Police"));
    assert_eq!(vec![(Some(2), 3, true)], readings("02-03 - Glass Onion"));
    assert_eq!(vec![(Some(1), 6, true)], readings("01.06 Karma Police"));
}

#[test]
fn a_disc_track_pair_a_dot_ends_is_still_a_pair() {
    assert_eq!(vec![(Some(1), 6, true)], readings("1-06. Karma Police"));
    assert_eq!(vec![(Some(1), 6, true)], readings("01-06.Karma Police"));
    assert_eq!(vec![(Some(1), 6, true)], readings("01.06.Karma Police"));
}

#[test]
fn a_scene_name_reads_its_leading_two_digit_number() {
    let none = Vec::<(Option<u16>, u16, bool)>::new();
    assert_eq!(
        [
            vec![(None, 10, true)],
            vec![(None, 1, true)],
            none.clone(),
            none.clone(),
            none.clone(),
            none,
        ],
        [
            readings("10-r_and_c--hold_us_down_(faze_action_reggae_remix)-sb"),
            readings("01-artist-title-group"),
            readings("Artist - 10-title"),
            readings("100-title"),
            readings("1-title"),
            readings("10-2pac"),
        ],
        "two digits, a dash and a letter read as the track only at the start of a name",
    );
}

#[test]
fn unnumbered_name_yields_nothing() {
    assert_eq!(
        Vec::<(Option<u16>, u16, bool)>::new(),
        readings("Karma Police")
    );
    assert_eq!(Vec::<(Option<u16>, u16, bool)>::new(), readings(""));
}

#[test]
fn a_number_after_the_artist_leads_and_one_in_the_title_is_no_reading() {
    assert_eq!(
        vec![(None, 1, true)],
        readings("skeewiff - 01 Blue Monday 2")
    );
    assert_eq!(
        vec![(None, 3, true)],
        readings("Artist - Album - 03 - Title")
    );
    assert_eq!(Vec::<(Option<u16>, u16, bool)>::new(), readings("Song 2"));
}

#[test]
fn two_number_fields_between_dashes_read_as_disc_and_track() {
    assert_eq!(
        vec![(Some(2), 23, true)],
        readings("Danny Byrd - Fast Soul Music - 02 - 23 - Soul Function")
    );
    assert_eq!(
        vec![(Some(1), 1, true)],
        readings("Chameleon - Points in Time 009 - 01 - 01 - Listen")
    );
    assert_eq!(
        vec![(None, 2, true), (None, 23, true)],
        readings("Artist - Album - 02 - 23"),
        "with no title field after them the two numbers stay tracks",
    );
    assert_eq!(
        vec![(None, 2, true), (None, 23, true)],
        readings("02 - 23 - Title"),
        "a number opening the name is no field between dashes",
    );
    assert_eq!(
        vec![(None, 7, true), (None, 1, true)],
        readings("Paul Kalkbrenner - 7 - 01 - Battery Park"),
        "with only the artist before them the first number is the album",
    );
}

#[test]
fn the_documented_pair_example_reads_as_disc_and_track() {
    assert_eq!(
        vec![(Some(2), 23, true)],
        readings("Artist - Album - 02 - 23 - Title")
    );
}

#[test]
fn four_digits_and_inner_pairs_are_read_but_do_not_lead() {
    assert_eq!(vec![(Some(1), 1, false)], readings("0101 Title"));
    assert_eq!(
        vec![(Some(19), 99, false), (None, 2, true)],
        readings("1999 - 02 Title")
    );
    assert_eq!(vec![(Some(20), 24, false)], readings("2024 Live Set"));
    assert_eq!(
        vec![(Some(2), 1, false)],
        readings("Orchestral Manoeuvres in the Dark_02-01_Bonus")
    );
}

#[test]
fn a_name_of_any_length_reads_promptly() {
    // Read in proportion to its length this takes a fraction of a second, by
    // the square of it a minute.
    const PROMPT: Duration = Duration::from_secs(5);
    const WORDS: usize = 100_000;

    for word in [" a", " -"] {
        let name = format!("04 - I Dream{}", word.repeat(WORDS));
        let started = Instant::now();
        let read = readings(&name);
        let took = started.elapsed();
        assert_eq!(vec![(None, 4, true)], read, "the number leads the name");
        assert!(
            took < PROMPT,
            "a peer's name ending in {WORDS} times `{word}` holds a worker for {took:?}",
        );
    }
}

fn placement(stem: &str) -> FilePlacement {
    FilePlacement::read(Path::new("/dl/Album/x.flac"), stem)
}

fn two_discs(disc: u16, track: u16) -> bool {
    matches!((disc, track), (1 | 2, 1..=3))
}

#[test]
fn a_name_gives_the_title_after_the_leading_number_naming_the_slot() {
    let title_at = |stem: &'static str, disc: u16, track: u16| {
        name_title(
            stem,
            FileSlot {
                disc,
                track: Some(track),
            },
        )
    };
    for (stem, disc, track, title) in [
        (
            "Kruder & Dorfmeister - 1995 - 01 - Johnson",
            1,
            1,
            Some("Johnson"),
        ),
        ("01 - Samba", 1, 1, Some("Samba")),
        ("22 - What's Goin' On", 1, 22, Some("What's Goin' On")),
        ("12.Exit Music", 1, 12, Some("Exit Music")),
        ("[03] Glass Onion", 1, 3, Some("Glass Onion")),
        ("1-06 Karma Police", 1, 6, Some("Karma Police")),
        ("01.06.Karma Police", 1, 6, Some("Karma Police")),
        ("02-03 - Glass Onion", 2, 3, Some("Glass Onion")),
        ("02-03 - Glass Onion", 1, 3, None),
        ("Artist - Album - 02 - 23 - Title", 2, 23, Some("Title")),
        ("Artist - Album - 02 - 23 - Title", 1, 2, None),
        ("01 - Samba", 1, 2, None),
        ("0101 Title", 1, 1, None),
        ("06", 1, 6, None),
        ("06 - ", 1, 6, None),
    ] {
        assert_eq!(
            title,
            title_at(stem, disc, track),
            "{stem:?} gives the title {title:?} at {disc}-{track}",
        );
    }
}

#[test]
fn a_year_the_album_does_not_confirm_yields_to_a_later_leading_number() {
    assert_eq!(
        FileSlot {
            disc: 1,
            track: Some(2)
        },
        placement("1999 - 02 Title").slot(&MusicTags::default(), two_discs),
        "a year is not disc 19 track 99",
    );
}

#[test]
fn four_digits_the_album_confirms_place_the_file() {
    assert_eq!(
        FileSlot {
            disc: 2,
            track: Some(1)
        },
        placement("0201 Title").slot(&MusicTags::default(), two_discs),
        "0201 is disc 2 track 1",
    );
}

#[test]
fn an_unconfirmed_year_places_nothing() {
    assert_eq!(
        FileSlot {
            disc: 1,
            track: None
        },
        placement("2024 Live Set").slot(&MusicTags::default(), two_discs),
        "a year never leads, so it is no fallback",
    );
}

#[test]
fn a_leading_number_the_album_lacks_still_places_the_file() {
    assert_eq!(
        FileSlot {
            disc: 1,
            track: Some(13)
        },
        placement("skeewiff - 13 Title").slot(&MusicTags::default(), two_discs),
        "the first leading reading is the fallback",
    );
}

#[test]
fn an_untagged_file_named_by_disc_and_track_fields_takes_that_slot() {
    let two_long_discs = |disc: u16, track: u16| matches!((disc, track), (1 | 2, 1..=30));
    assert_eq!(
        FileSlot {
            disc: 2,
            track: Some(23)
        },
        placement("Danny Byrd - Fast Soul Music - 02 - 23 - Soul Function")
            .slot(&MusicTags::default(), two_long_discs),
        "the fields name disc 2 track 23, not track 2",
    );
}

#[test]
fn an_album_named_by_a_number_is_no_disc() {
    let track_one = MusicTags {
        track: Some(1),
        ..MusicTags::default()
    };
    let one_disc = |disc: u16, track: u16| disc == 1 && (1..=12).contains(&track);
    assert_eq!(
        FileSlot {
            disc: 1,
            track: Some(1)
        },
        placement("Paul Kalkbrenner - 7 - 01 - Battery Park").slot(&track_one, one_disc),
        "the album `7` names no disc 7",
    );
}

#[test]
fn an_inner_pair_names_the_disc_the_tags_leave_out() {
    let track_one = MusicTags {
        track: Some(1),
        ..MusicTags::default()
    };
    assert_eq!(
        FileSlot {
            disc: 2,
            track: Some(1)
        },
        placement("Artist_02-01_Bonus").slot(&track_one, two_discs),
        "the tag names track 1 and the name disc 2",
    );
}

#[test]
fn the_disc_tag_outranks_a_name_naming_another_disc() {
    let disc_one = MusicTags {
        disc: Some(1),
        ..MusicTags::default()
    };
    assert_eq!(
        FileSlot {
            disc: 1,
            track: None
        },
        placement("0201 Title").slot(&disc_one, two_discs),
        "the name's disc 2 reading is set aside, so no track is named",
    );
}

// The reading's disc 20 contradicts the tag, so the later ` - 01` places the file.
#[test]
fn a_reading_whose_disc_the_tag_contradicts_is_set_aside() {
    let one_disc = |disc: u16, track: u16| disc == 1 && (1..=5).contains(&track);
    let disc_one = MusicTags {
        disc: Some(1),
        ..MusicTags::default()
    };
    assert_eq!(
        FileSlot {
            disc: 1,
            track: Some(1)
        },
        placement("Artist - 2003 - Album - 01 - Title").slot(&disc_one, one_disc)
    );
}

#[test]
fn disc_from_disc_n_folder() {
    let path = Path::new("/dl/Album/Disc 2/06 - Track.flac");
    assert_eq!(Some(2), disc_from_folder(path));
}

#[test]
fn disc_from_cd_n_folder_case_insensitive() {
    assert_eq!(
        Some(3),
        disc_from_folder(Path::new("/dl/Album/CD 3/06.flac"))
    );
    assert_eq!(
        Some(1),
        disc_from_folder(Path::new("/dl/Album/disc.1/06.flac"))
    );
}

#[test]
fn disc_from_a_disc_folder_written_without_a_space() {
    for (folder, disc) in [("CD1", 1), ("cd02", 2), ("Disc3", 3), ("Disk4", 4)] {
        assert_eq!(
            Some(disc),
            disc_from_folder(&Path::new("/dl/Album").join(folder).join("06.flac")),
            "{folder}",
        );
    }
}

#[test]
fn disc_from_disc_n_with_title() {
    assert_eq!(
        Some(2),
        disc_from_folder(Path::new("/dl/Album/Disc 2 - The Second/06.flac"))
    );
}

#[test]
fn no_disc_folder_yields_none() {
    assert_eq!(
        None,
        disc_from_folder(Path::new("/dl/Album/06 - Track.flac"))
    );
}
