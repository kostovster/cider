use super::{build_slsk_url, is_complete, releases};
use crate::error::ParseErrorKind;
use cider_core::{AudioAttributes, ReleaseProtocol, SourceSignals};

const TWO_FILE_BODY: &str = r#"{"id":"s1","isComplete":true,"responses":[{"username":"peer one","hasFreeUploadSlot":true,"uploadSpeed":512000,"queueLength":3,"files":[{"filename":"@@abc\\Music\\Album\\01 - Song.flac","size":42000000,"bitRate":1000},{"filename":"@@abc\\Music\\Album\\02 - Song.mp3","size":7000000}]}]}"#;

fn pct_decode(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("hex is ascii");
            out.push(u8::from_str_radix(hex, 16).expect("valid hex pair"));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).expect("decoded utf-8")
}

#[test]
fn maps_each_file_to_a_release_with_signals_and_slsk_url() {
    let parsed = releases(TWO_FILE_BODY).expect("well-formed body parses");
    assert_eq!(2, parsed.len());

    let flac = &parsed[0];
    assert_eq!(r"@@abc\Music\Album\01 - Song.flac", flac.title);
    assert_eq!(42_000_000, flac.size_bytes);
    assert_eq!(None, flac.seeders);
    assert_eq!(None, flac.leechers);
    assert_eq!(
        ReleaseProtocol::Soulseek,
        flac.protocol,
        "a Soulseek file is a Soulseek release"
    );
    assert_eq!(
        Some(SourceSignals {
            free_slot: true,
            avg_speed_bps: 512_000,
            queue_len: 3,
        }),
        flac.source_signals,
    );
    assert_eq!(
        Some(AudioAttributes {
            bitrate_kbps: Some(1000),
            bit_depth: None,
            sample_rate_hz: None,
            length_secs: None,
        }),
        flac.audio,
        "the flac file's wire bitRate is surfaced onto audio",
    );
    // The peer + remote path are recoverable from the slsk:// URL.
    assert_eq!("slsk", flac.download_url.scheme());
    assert_eq!(
        "peer one",
        pct_decode(flac.download_url.host_str().expect("host present"))
    );
    assert_eq!(
        r"@@abc\Music\Album\01 - Song.flac",
        pct_decode(flac.download_url.path().trim_start_matches('/'))
    );

    let mp3 = &parsed[1];
    assert_eq!(r"@@abc\Music\Album\02 - Song.mp3", mp3.title);
    assert_eq!(
        None, mp3.audio,
        "a file reporting no wire audio attributes has no audio",
    );
}

#[test]
fn is_complete_reads_the_flag() {
    assert!(is_complete(r#"{"isComplete":true,"responses":[]}"#));
    assert!(!is_complete(r#"{"isComplete":false,"responses":[]}"#));
}

#[test]
fn is_complete_is_false_for_unparseable_body() {
    assert!(!is_complete("not json"));
}

#[test]
fn malformed_json_is_an_invalid_value_error() {
    let err = releases("not json at all").expect_err("malformed body must error");
    assert_eq!(ParseErrorKind::InvalidValue, err.kind);
}

#[test]
fn slsk_url_round_trips_percent_and_non_ascii_bytes() {
    // A literal '%' and multi-byte UTF-8 in the peer and path must survive the
    // percent-encode -> Url::parse -> host/path -> pct_decode round-trip as one
    // opaque component each (the peer edits its own shares; we control none of it).
    let peer = "MixedCasePeer_100%\u{00fc}ber";
    let file = "Na\u{00ef}ve %20 \u{65e5}\u{672c}.flac";
    let body = format!(
        r#"{{"isComplete":true,"responses":[{{"username":"{peer}","hasFreeUploadSlot":false,"uploadSpeed":0,"queueLength":0,"files":[{{"filename":"{file}","size":1}}]}}]}}"#
    );
    let parsed = releases(&body).expect("well-formed body parses");
    assert_eq!(1, parsed.len());
    let url = &parsed[0].download_url;
    assert_eq!("slsk", url.scheme());
    assert_eq!(
        peer,
        pct_decode(url.host_str().expect("host present")),
        "the peer round-trips through the encoded host",
    );
    assert_eq!(
        file,
        pct_decode(url.path().trim_start_matches('/')),
        "the path round-trips through the encoded path",
    );
}

#[test]
fn slsk_url_preserves_peer_case_through_the_grab_seam() {
    // Soulseek usernames are case-sensitive. The
    // emitted URL's SERIALIZED form must therefore carry the peer byte-for-byte
    // — url::Url must not normalise/lowercase it.
    let peer = "DJ_Kool_MixedCase";
    let file = "Folder/Track.flac";
    let body = format!(
        r#"{{"isComplete":true,"responses":[{{"username":"{peer}","hasFreeUploadSlot":false,"uploadSpeed":0,"queueLength":0,"files":[{{"filename":"{file}","size":1}}]}}]}}"#
    );
    let parsed = releases(&body).expect("well-formed body parses");
    assert_eq!(1, parsed.len());
    let serialized = parsed[0].download_url.as_str();
    let rest = serialized
        .strip_prefix("slsk://")
        .expect("slsk:// prefix present");
    let (peer_enc, _path_enc) = rest.split_once('/').expect("peer/path split");
    assert_eq!(
        peer,
        pct_decode(peer_enc),
        "the peer must survive the grab seam byte-for-byte (case-sensitive)",
    );
    // url::Url uses the opaque-host parser for the non-special `slsk://`
    // scheme (special schemes lowercase the host; slsk is not one), so the
    // peer's case is preserved via host_str() too — verified here so a future
    // url-crate regression to case-folding would fail loudly rather than
    // silently mis-address a case-sensitive Soulseek username.
    assert_eq!(
        peer,
        pct_decode(parsed[0].download_url.host_str().expect("host present")),
        "url::Url preserves the opaque-host case for slsk://",
    );
}

// A link's release id is the SHA-256 of these bytes.
#[test]
fn a_peer_file_link_spells_its_peer_and_path_as_recorded() {
    let links: Vec<Option<String>> = [
        ("Peer", "Album"),
        ("MixedCase", "Album/"),
        ("a/b", r"Music\Album\"),
        ("ev/il?x#y", r"Music\.."),
        ("Ünï", "a.b"),
        ("Peer", "Déjà Vu"),
        ("Peer", ".."),
        ("", "Album"),
        ("Peer", ""),
    ]
    .into_iter()
    .map(|(peer, path)| build_slsk_url(peer, path).map(|url| url.as_str().to_owned()))
    .collect();
    assert_eq!(
        vec![
            Some("slsk://Peer/Album".to_owned()),
            Some("slsk://MixedCase/Album%2F".to_owned()),
            Some("slsk://a%2Fb/Music%5CAlbum%5C".to_owned()),
            Some("slsk://ev%2Fil%3Fx%23y/Music%5C%2E%2E".to_owned()),
            Some("slsk://%C3%9Cn%C3%AF/a%2Eb".to_owned()),
            Some("slsk://Peer/D%C3%A9j%C3%A0%20Vu".to_owned()),
            Some("slsk://Peer/".to_owned()),
            None,
            None,
        ],
        links,
    );
}

#[test]
fn a_file_whose_peer_or_path_holds_a_control_character_is_left_out() {
    let peer = |username: &str, filenames: &[&str]| {
        serde_json::json!({
            "username": username,
            "files": filenames
                .iter()
                .map(|filename| serde_json::json!({"filename": filename, "size": 1}))
                .collect::<Vec<_>>(),
        })
    };
    let body = serde_json::json!({
        "isComplete": true,
        "responses": [
            peer(
                "one",
                &[
                    "\0\\A\\01 - One.flac",
                    "A\\02 - \nTwo.flac",
                    "A\\03 - Three\u{7f}.flac",
                    r"A\04 - Four.flac",
                ],
            ),
            peer("\0two", &[r"B\01 - One.flac"]),
            peer("three", &["C\\01 - Don\u{92}t.flac"]),
        ],
    });
    let titles: Vec<String> = releases(&body.to_string())
        .expect("a body with odd names parses")
        .into_iter()
        .map(|row| row.title)
        .collect();
    assert_eq!(
        vec![r"A\04 - Four.flac", "C\\01 - Don\u{92}t.flac"],
        titles,
        "the same peer's other file and the other peers' files are read, a name in an older \
             8-bit encoding included",
    );
}

#[test]
fn empty_responses_yield_no_releases() {
    let parsed = releases(r#"{"isComplete":true,"responses":[]}"#).expect("parses");
    assert!(parsed.is_empty());
}

#[test]
fn the_search_row_carries_the_file_length_slskd_reports() {
    let body = r#"{"isComplete":true,"responses":[{"username":"p","files":[{"filename":"A\\01 - One.flac","size":1,"length":245},{"filename":"A\\02 - Two.flac","size":1}]}]}"#;
    let parsed = releases(body).expect("a body with file lengths parses");
    assert_eq!(
        Some(AudioAttributes {
            length_secs: Some(245),
            ..AudioAttributes::default()
        }),
        parsed[0].audio,
        "slskd's length, in seconds, rides on the file's row",
    );
    assert_eq!(
        None, parsed[1].audio,
        "a file slskd gives no length carries none"
    );
}

#[test]
fn a_peer_reporting_a_negative_length_does_not_fail_the_whole_search_response() {
    let body = r#"{"isComplete":true,"responses":[{"username":"p","files":[{"filename":"A\\01 - One.flac","size":1,"length":245}]},{"username":"q","files":[{"filename":"B\\01 - Two.flac","size":1,"length":-1}]}]}"#;
    let parsed = releases(body);
    assert!(
        parsed
            .as_ref()
            .is_ok_and(|rows| rows.iter().any(|row| row.title == r"A\01 - One.flac")),
        "one peer's bad length must not drop every other peer's rows: {:?}",
        parsed.map(|rows| rows.len()),
    );
}

#[test]
fn a_length_out_of_range_reads_as_no_length_for_that_file_alone() {
    let body = r#"{"isComplete":true,"responses":[{"username":"q","files":[{"filename":"B\\01 - Two.flac","size":1,"length":-1},{"filename":"B\\02 - Three.flac","size":1,"length":4294967296},{"filename":"B\\03 - Four.flac","size":1,"length":"long"},{"filename":"B\\04 - Five.flac","size":1,"length":200}]}]}"#;
    let lengths: Vec<Option<u32>> = releases(body)
        .expect("a body with malformed lengths still parses")
        .iter()
        .map(|row| row.audio.and_then(|audio| audio.length_secs))
        .collect();
    assert_eq!(
        vec![None, None, None, Some(200)],
        lengths,
        "every file is kept, and a negative, oversized or non-numeric length reads as none",
    );
}

#[test]
fn a_number_out_of_range_reads_as_not_stated() {
    let rows = |of_peer: &str, of_file: &str| {
        let body = format!(
            r#"{{"isComplete":true,"responses":[{{"username":"q",{of_peer}"files":[{{{of_file}"filename":"B\\01 - One.mp3"}}]}},{{"username":"p","files":[{{"filename":"A\\01 - One.mp3","size":1}}]}}]}}"#
        );
        releases(&body).map(|rows| {
            rows.into_iter()
                .map(|row| (row.title, row.size_bytes, row.source_signals, row.audio))
                .collect::<Vec<_>>()
        })
    };
    let unstated = rows("", "").expect("a body stating no number parses");
    assert_eq!(2, unstated.len(), "a file stating no number is offered");

    let differing: Vec<String> = ["-1", "18446744073709551616", r#""many""#]
        .into_iter()
        .flat_map(|number| {
            let of_peer = ["uploadSpeed", "queueLength"]
                .map(|field| (format!(r#""{field}":{number},"#), String::new()));
            let of_file = ["size", "bitRate", "sampleRate", "bitDepth"]
                .map(|field| (String::new(), format!(r#""{field}":{number},"#)));
            of_peer.into_iter().chain(of_file)
        })
        .filter(|(of_peer, of_file)| !rows(of_peer, of_file).is_ok_and(|read| read == unstated))
        .map(|(of_peer, of_file)| of_peer + &of_file)
        .collect();
    assert_eq!(
        Vec::<String>::new(),
        differing,
        "each reads as if the answer did not state it, for its own peer or file alone",
    );
}
