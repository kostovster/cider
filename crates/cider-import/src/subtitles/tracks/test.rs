use std::collections::BTreeSet;
use std::time::Duration;

use cider_core::SubtitleLanguage;
use serde_json::{Value, json};

use super::{SoundTrack, Tracks};

#[test]
fn flags_lie_and_titles_tell() {
    let tracks = tracks(&[
        text(2, "eng", "English (SDH)", json!({})),
        text(3, "eng", "English (Forced)", json!({})),
        text(4, "eng", "", json!({ "forced": 1 })),
        text(5, "eng", "", json!({ "hearing_impaired": 1 })),
        text(6, "eng", "English [CC]", json!({})),
        text(7, "eng", "Success", json!({})),
        text(8, "bul", "forced", json!({})),
        text(9, "spa", "Latin America", json!({})),
    ]);

    assert_eq!(
        (
            [7, 2, 5, 6].as_slice(),
            &BTreeSet::from([SubtitleLanguage::English, SubtitleLanguage::Spanish]),
        ),
        (tracks.english_texts(), tracks.languages()),
        "plain text first, a forced track is none, and half a word says nothing",
    );
}

#[test]
fn the_sound_is_chosen_by_language_never_by_place() {
    let tracks = tracks(&[
        sound(1, Some("tur"), "", json!({}), 6),
        sound(2, Some("eng"), "English Descriptive Audio", json!({}), 2),
        sound(3, Some("eng"), "", json!({ "visual_impaired": 1 }), 2),
        sound(4, Some("en-US"), "", json!({}), 8),
        sound(5, Some("eng"), "", json!({}), 2),
    ]);

    assert_eq!(
        Some(SoundTrack {
            index: 4,
            channels: 8,
        }),
        tracks.english_sound(),
    );
}

#[test]
fn an_untagged_sound_counts_only_alone() {
    let untagged = |index, tag| sound(index, tag, "", json!({}), 2);
    let index_of = |streams: &[Value]| tracks(streams).english_sound().map(|sound| sound.index);

    assert_eq!(
        [Some(1), Some(1), None, None],
        [
            index_of(&[untagged(1, None)]),
            index_of(&[untagged(1, Some("und"))]),
            index_of(&[untagged(1, None), untagged(2, None)]),
            index_of(&[untagged(1, Some("fre"))]),
        ],
        "alone without a tag, alone tagged undetermined, one of two, another language's",
    );
}

#[test]
fn a_picture_track_has_its_language_but_is_no_text() {
    let drawn =
        |index, codec: &str, tag| stream(index, "subtitle", codec, Some(tag), "", json!({}));
    let tracks = tracks(&[
        drawn(1, "hdmv_pgs_subtitle", "eng"),
        drawn(2, "dvd_subtitle", "ger"),
        drawn(3, "", "bul"),
    ]);

    assert_eq!(
        (
            [].as_slice(),
            &BTreeSet::from([
                SubtitleLanguage::English,
                SubtitleLanguage::German,
                SubtitleLanguage::Bulgarian,
            ]),
        ),
        (tracks.english_texts(), tracks.languages()),
    );
}

#[test]
fn a_commentary_is_neither_text_nor_sound() {
    let tracks = tracks(&[
        sound(1, Some("eng"), "Director's Commentary", json!({}), 2),
        sound(2, Some("eng"), "", json!({ "comment": 1 }), 2),
        text(3, "eng", "Commentary", json!({})),
        text(4, "ger", "", json!({ "comment": 1 })),
    ]);

    assert_eq!(
        (None, [].as_slice(), &BTreeSet::new()),
        (
            tracks.english_sound(),
            tracks.english_texts(),
            tracks.languages(),
        ),
    );
}

#[test]
fn only_a_picture_of_a_captioned_kind_may_hold_captions() {
    let picture =
        |index, codec: &str, disposition| stream(index, "video", codec, None, "", disposition);
    let cover = || picture(0, "mjpeg", json!({ "attached_pic": 1 }));

    assert_eq!(
        [true, true, false, false, false],
        [
            vec![picture(0, "h264", json!({}))],
            vec![cover(), picture(1, "hevc", json!({}))],
            vec![picture(0, "av1", json!({})), picture(1, "h264", json!({}))],
            vec![cover()],
            Vec::new(),
        ]
        .map(|streams| tracks(&streams).may_hold_captions()),
        "a cover is no picture, and the first picture is the film's",
    );
}

#[test]
fn a_length_that_is_none_does_not_read() {
    let answer = |format: Value| {
        let answer = json!({ "streams": [], "format": format });
        Tracks::parse(answer.to_string().as_bytes()).map(|tracks| tracks.length())
    };

    assert_eq!(
        Duration::from_millis(5_400_123),
        answer(json!({ "duration": "5400.123000" })).expect("a film's length"),
    );
    for format in [
        json!({}),
        json!({ "duration": "N/A" }),
        json!({ "duration": "-1" }),
        json!({ "duration": "NaN" }),
        json!({ "duration": "1e19" }),
        json!({ "duration": "604801" }),
    ] {
        assert!(answer(format.clone()).is_err(), "{format} states no length");
    }
}

fn tracks(streams: &[Value]) -> Tracks {
    let answer = json!({
        "programs": [],
        "streams": streams,
        "format": { "duration": "60.000000" },
    });
    Tracks::parse(answer.to_string().as_bytes()).expect("a list of tracks")
}

fn text(index: u32, language: &str, title: &str, disposition: Value) -> Value {
    stream(
        index,
        "subtitle",
        "subrip",
        Some(language),
        title,
        disposition,
    )
}

fn sound(
    index: u32,
    language: Option<&str>,
    title: &str,
    disposition: Value,
    channels: u16,
) -> Value {
    let mut stream = stream(index, "audio", "eac3", language, title, disposition);
    stream["channels"] = json!(channels);
    stream
}

fn stream(
    index: u32,
    kind: &str,
    codec: &str,
    language: Option<&str>,
    title: &str,
    disposition: Value,
) -> Value {
    let mut tags = json!({});
    if let Some(language) = language {
        tags["language"] = json!(language);
    }
    if !title.is_empty() {
        tags["title"] = json!(title);
    }
    let mut stream = json!({
        "index": index,
        "codec_name": codec,
        "codec_type": kind,
        "tags": tags,
    });
    stream["disposition"] = disposition;
    stream
}
