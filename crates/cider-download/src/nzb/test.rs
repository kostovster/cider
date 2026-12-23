use std::ops::Range;

use bytes::Bytes;
use url::Url;

use crate::client::{CopyFault, DownloadError, FileSelection, ReleaseUrl, WantedFiles};

use super::{NOT_AN_NZB, NZB_WITHOUT_CONTENT, Nzb, NzbUpload, Unreadable};

const TITLE: &str = "Example.Show.S01.1080p.WEB-DL.H264-GRP";
const NAMED_FLAC_ALBUM: &[u8] = include_bytes!("../../tests/fixtures/nzb/named-flac-album.nzb");
const RAR_SET: &[u8] = include_bytes!("../../tests/fixtures/nzb/rar-set.nzb");
const OBFUSCATED: &[u8] = include_bytes!("../../tests/fixtures/nzb/obfuscated.nzb");
const TV_PACK: &[u8] = include_bytes!("../../tests/fixtures/nzb/tv-pack.nzb");
const CAPTURED_NZBS: [&[u8]; 4] = [
    include_bytes!("../../tests/fixtures/nzb/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.nzb"),
    include_bytes!("../../tests/fixtures/nzb/Cider.Missing.Movie.2024.1080p.WEB-DL.x264-GRP.nzb"),
    include_bytes!("../../tests/fixtures/nzb/Cider.Pack.Show.S01.1080p.WEB-DL.x264-GRP.nzb"),
    include_bytes!("../../tests/fixtures/nzb/Cider.Slow.Show.S01E01.1080p.WEB-DL.x264-GRP.nzb"),
];
const FLAC_FILES: [&str; 18] = [
    "01 - Example Artist - Morning Tide.flac",
    "02 - Example Artist - Glass Harbour.flac",
    "03 - Example Artist - Paper Lanterns.flac",
    "04 - Example Artist - Salt & Iron.flac",
    "05 - Example Artist - Low Orbit.flac",
    "06 - Example Artist - The Long Field.flac",
    "07 - Example Artist - Copper Sky.flac",
    "08 - Example Artist - Night Ferry.flac",
    "09 - Example Artist - Stillwater.flac",
    "10 - Example Artist - Wire and Wind.flac",
    "11 - Example Artist - Lighthouse Keeper.flac",
    "12 - Example Artist - Ashfall.flac",
    "13 - Example Artist - Northbound.flac",
    "14 - Example Artist - Home Again.flac",
    "Example Artist - Example Album.nfo",
    "Example Artist - Example Album.sfv",
    "Example Artist - Example Album.par2",
    "Example Artist - Example Album.vol00+01.par2",
];
const TV_FILES: [&str; 13] = [
    "Example.Show.S01E01.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E02.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E03.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E04.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E05.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E06.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E07.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E08.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E09.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01E10.1080p.WEB-DL.H264-GRP.mkv",
    "Example.Show.S01.1080p.WEB-DL.H264-GRP.par2",
    "Example.Show.S01.1080p.WEB-DL.H264-GRP.vol00+01.PAR2",
    "Example.Show.S01.1080p.WEB-DL.H264-GRP.vol01+02.par2",
];

#[test]
fn keeping_two_tracks_of_a_named_flac_post_keeps_their_files_and_no_par2() {
    let kept = [FLAC_FILES[1], FLAC_FILES[3]];
    let trimmed = trimmed(NAMED_FLAC_ALBUM, &kept);

    assert_eq!(
        (
            without(NAMED_FLAC_ALBUM, &others(&FLAC_FILES, &kept)),
            Some(false)
        ),
        (
            trimmed.as_deref().map(<[u8]>::to_vec),
            trimmed.map(|nzb| find(&nzb, b".par2", 0).is_some()),
        ),
        "the two tracks' files stay byte for byte, every other file and every par2 goes",
    );
}

#[test]
fn keeping_a_file_of_a_rar_set_is_refused() {
    assert_eq!(
        (true, None),
        (
            Nzb::parse(RAR_SET).is_ok(),
            trimmed(RAR_SET, &["example.show.s02e03.1080p.mkv"]),
        ),
        "a RAR set lists no file the archive holds",
    );
}

#[test]
fn keeping_a_file_of_an_obfuscated_post_is_refused() {
    assert_eq!(
        (true, None),
        (
            Nzb::parse(OBFUSCATED).is_ok(),
            trimmed(
                OBFUSCATED,
                &["Example.Show.S01E01.1080p.WEB-DL.H264-GRP.mkv"]
            ),
        ),
        "an obfuscated post lists no file by its real name",
    );
}

#[test]
fn keeping_two_episodes_of_a_tv_pack_drops_the_others_and_every_par2() {
    let kept = [TV_FILES[1], TV_FILES[4]];

    assert_eq!(
        (without(TV_PACK, &others(&TV_FILES, &kept)), None),
        (
            trimmed(TV_PACK, &kept).map(|nzb| nzb.to_vec()),
            trimmed(TV_PACK, &[TV_FILES[1], TV_FILES[10]]),
        ),
        "two episodes keep their files alone; a wanted par2 refuses the trim",
    );
}

#[test]
fn file_names_are_the_quoted_names_a_trim_can_keep() {
    let names: Vec<String> = Nzb::parse(NAMED_FLAC_ALBUM)
        .map(|nzb| nzb.file_names().map(str::to_owned).collect())
        .unwrap_or_default();

    assert_eq!(
        FLAC_FILES[..15].to_vec(),
        names,
        "the fourteen tracks and the .nfo, never a .par2, a volume or the .sfv",
    );
}

#[test]
fn a_trim_drops_every_sfv_too() {
    let sfv = FLAC_FILES[15];

    assert_eq!(
        (None, Some(false)),
        (
            trimmed(NAMED_FLAC_ALBUM, &[FLAC_FILES[0], sfv]),
            trimmed(NAMED_FLAC_ALBUM, &[FLAC_FILES[0]]).map(|nzb| find(&nzb, b".sfv", 0).is_some()),
        ),
        "a wanted .sfv refuses the trim as a wanted .par2 does, and no trim keeps one",
    );
}

#[test]
fn a_trimmed_nzb_keeps_its_head_and_kept_files_byte_for_byte() {
    let kept = [FLAC_FILES[0], FLAC_FILES[6], FLAC_FILES[13]];
    let trimmed = trimmed(NAMED_FLAC_ALBUM, &kept).unwrap_or_default();
    let head = find(NAMED_FLAC_ALBUM, b"<file", 0).map(|start| &NAMED_FLAC_ALBUM[..start]);

    assert_eq!(
        (
            FLAC_FILES.map(|name| kept.contains(&name)).to_vec(),
            Some(true),
        ),
        (
            named(&trimmed, &FLAC_FILES),
            head.map(|head| trimmed.starts_with(head)),
        ),
        "the trimmed NZB reads back naming exactly the kept files behind the same head",
    );
}

#[test]
fn a_wanted_name_the_nzb_lacks_refuses_the_trim() {
    assert_eq!(
        None,
        trimmed(
            NAMED_FLAC_ALBUM,
            &[FLAC_FILES[0], "15 - Example Artist - Hidden Track.flac"],
        ),
        "one chosen file the NZB lacks refuses the trim, though another is listed",
    );
}

#[test]
fn a_subject_with_a_character_reference_names_its_file() {
    let body = nzb_of(&[
        "subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"",
        "subject=\"[2/3] - &#34;b.mkv&#34; yEnc (1/1)\"",
        "subject=\"[3/3] - &#x22;c&#x2E;mkv&#x22; yEnc (1/1)\"",
    ]);

    assert_eq!(
        vec![true; 3],
        named(&body, &["a.mkv", "b.mkv", "c.mkv"]),
        "&quot;, &#34; and &#x22; each quote the name",
    );
}

#[test]
fn a_subject_with_an_unknown_entity_names_no_file() {
    let body = nzb_of(&[
        "subject=\"[1/3] - &quot;caf&eacute;.flac&quot; yEnc (1/1)\"",
        "subject=\"[2/3] - &quot;&foo;.flac&quot; yEnc (1/1)\"",
        "subject=\"[3/3] - &quot;ok.flac&quot; yEnc (1/1)\"",
    ]);

    assert_eq!(
        vec![false, false, false, false, true],
        named(
            &body,
            &[
                "café.flac",
                "caf&eacute;.flac",
                "&foo;.flac",
                ".flac",
                "ok.flac"
            ],
        ),
        "an entity outside XML's five names no file, and the NZB still reads",
    );
}

#[test]
fn a_doctype_entity_is_never_expanded() {
    let body = br#"<?xml version="1.0"?>
<!DOCTYPE nzb [
 <!ENTITY lol "lol">
 <!ENTITY lol1 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
 <!ENTITY lol2 "&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;">
 <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
 <!ENTITY lol4 "&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;">
 <!ENTITY lol5 "&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;">
 <!ENTITY lol6 "&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;">
 <!ENTITY lol7 "&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;">
 <!ENTITY lol8 "&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;">
 <!ENTITY lol9 "&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;">
]>
<nzb><file subject="&quot;&lol9;.mkv&quot;"><segments/></file><file subject="&quot;ok.mkv&quot;"><segments/></file></nzb>"#;

    assert_eq!(
        ("malformed", vec![false, false]),
        (verdict(body), named(body, &["&lol9;.mkv", "ok.mkv"])),
        "a document type declaring entities is refused before any is read, let alone expanded",
    );
}

#[test]
fn a_file_element_the_trim_does_not_see_refuses_the_trim() {
    let only = FileSelection::Only(WantedFiles::one("a.mkv".to_owned()));
    let bodies: [&'static [u8]; 2] = [
        b"<nzb><file subject=\"&quot;a.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">a@x</segment></segments></file>\
<FILE subject=\"&quot;b.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">b@x</segment></segments></FILE></nzb>",
        b"<!DOCTYPE nzb [<!ENTITY b \"<file subject='b.mkv'><segments><segment bytes='1' number='1'>b@x</segment></segments></file>\">]>\
<nzb><file subject=\"&quot;a.mkv&quot;\"><segments><segment bytes=\"1\" number=\"1\">a@x</segment></segments></file>&b;</nzb>",
    ];

    assert_eq!(
        vec![true; bodies.len()],
        bodies
            .iter()
            .map(|body| matches!(
                nzb_link(Some(body)).map(|release| NzbUpload::of(release, TITLE, &only)),
                Some(Err(DownloadError::CopyRefused { .. }))
            ))
            .collect::<Vec<_>>(),
        "a trim to a.mkv is refused when a daemon would also find b.mkv",
    );
}

#[test]
fn an_entity_reference_other_than_xml_s_five_in_the_body_is_malformed() {
    let bodies: [&[u8]; 3] = [
        b"<nzb><head><meta type=\"title\">Caf&eacute;</meta></head></nzb>",
        b"<nzb><head><meta type=\"title\">Salt &amp; Iron &#38; &#x26;</meta></head></nzb>",
        b"<nzb><head><meta type=\"title\">x</meta></head></nzb>",
    ];

    assert_eq!(
        vec!["malformed", "an NZB", "an NZB"],
        bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
        "only XML's five entities and character references may appear in the body",
    );
}

#[test]
fn a_file_inside_a_file_is_not_an_nzb() {
    assert_eq!(
        "malformed",
        verdict(
            b"<nzb><file subject=\"&quot;a.mkv&quot;\"><file subject=\"&quot;b.mkv&quot;\"></file></file></nzb>"
        ),
        "a file nested in a file breaks the NZB",
    );
}

#[test]
fn a_file_element_off_the_root_prefixed_or_in_capitals_is_malformed() {
    let bodies: [&[u8]; 5] = [
        b"<nzb><head><file subject=\"&quot;a.mkv&quot;\"/></head></nzb>",
        b"<nzb><group><file subject=\"&quot;a.mkv&quot;\"><segments/></file></group></nzb>",
        b"<nzb xmlns:n=\"urn:x\"><n:file subject=\"&quot;a.mkv&quot;\"><segments/></n:file></nzb>",
        b"<nzb><FILE subject=\"&quot;a.mkv&quot;\"><segments/></FILE></nzb>",
        b"<nzb><File subject=\"&quot;a.mkv&quot;\"/></nzb>",
    ];

    assert_eq!(
        vec!["malformed"; bodies.len()],
        bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
        "a file element a trim would not see is refused, so none survives a trim",
    );
}

#[test]
fn a_quoted_name_with_a_separator_names_no_file() {
    let names = [
        "../x.flac",
        "a/b.flac",
        "a\\b.flac",
        "..",
        "a\u{9}b.flac",
        "",
    ];
    let body = nzb_of(&[
        "subject=\"&quot;../x.flac&quot;\"",
        "subject=\"&quot;a/b.flac&quot;\"",
        "subject=\"&quot;a\\b.flac&quot;\"",
        "subject=\"&quot;..&quot;\"",
        "subject=\"&quot;a&#9;b.flac&quot;\"",
        "subject=\"&quot;&quot;\"",
    ]);

    assert_eq!(
        vec![false; names.len()],
        named(&body, &names),
        "a separator, a dot path, a control character or nothing quoted names no file",
    );
}

#[test]
fn a_byte_order_marked_crlf_nzb_trims_to_one_file() {
    let body = b"\xEF\xBB\xBF<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
<!DOCTYPE nzb PUBLIC \"-//newzBin//DTD NZB 1.1//EN\" \"http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd\">\r\n\
<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\r\n\
<head><meta type=\"title\">Example</meta></head>\r\n\
<file poster=\"p@example.invalid\" subject=\"[1/2] - &quot;a.mkv&quot; yEnc (1/1)\">\r\n\
<groups><group>alt.binaries.test</group></groups>\r\n\
<segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments>\r\n\
</file>\r\n\
<file poster=\"p@example.invalid\" subject=\"[2/2] - &quot;b.mkv&quot; yEnc (1/1)\">\r\n\
<groups><group>alt.binaries.test</group></groups>\r\n\
<segments><segment bytes=\"1\" number=\"1\">b@news.example.invalid</segment></segments>\r\n\
</file>\r\n\
</nzb>\r\n";

    assert_eq!(
        (without(body, &["b.mkv"]), without(body, &["a.mkv"])),
        (
            trimmed(body, &["a.mkv"]).map(|nzb| nzb.to_vec()),
            trimmed(body, &["b.mkv"]).map(|nzb| nzb.to_vec()),
        ),
        "each trim removes exactly the other file's element, past the byte-order mark",
    );
}

#[test]
fn a_body_behind_two_byte_order_marks_is_malformed() {
    let body =
        b"\xEF\xBB\xBF\xEF\xBB\xBF<nzb>\n<file subject=\"&quot;a.mkv&quot;\"><segments/></file>\n\
<file subject=\"&quot;b.mkv&quot;\"><segments/></file>\n</nzb>\n";

    assert_eq!(
        ("malformed", None),
        (verdict(body), trimmed(body, &["a.mkv"])),
        "a second byte-order mark would shift every span, so the body is refused, never cut",
    );
}

#[test]
fn two_files_of_one_name_are_both_kept() {
    let body = nzb_of(&[
        "subject=\"&quot;a.mkv&quot;\"",
        "subject=\"&quot;b.mkv&quot;\"",
        "subject=\"&quot;a.mkv&quot; again\"",
    ]);

    assert_eq!(
        Some(2),
        trimmed(&body, &["a.mkv"]).map(|nzb| count(&nzb, b"<file")),
        "both files quoting a.mkv stay",
    );
}

#[test]
fn an_attribute_error_on_one_file_names_no_file_and_keeps_the_parse() {
    let body = nzb_of(&[
        "subject=\"&quot;a.mkv&quot;\" subject=\"&quot;a.mkv&quot;\"",
        "subject=&quot;b.mkv&quot;",
        "subject=\"&quot;ok.mkv&quot;\"",
    ]);

    assert_eq!(
        vec![false, false, true],
        named(&body, &["a.mkv", "b.mkv", "ok.mkv"]),
        "a duplicated or unquoted attribute names no file; the next file still reads",
    );
}

#[test]
fn an_nzb_with_no_files_parses() {
    let bodies: [&[u8]; 3] = [
        b"<nzb/>",
        b"<?xml version=\"1.0\"?><nzb></nzb>",
        b"<nzb></nzb>unread <trailing",
    ];

    assert_eq!(
        vec![(true, None); 3],
        bodies
            .iter()
            .map(|body| (Nzb::parse(body).is_ok(), trimmed(body, &["a.mkv"])))
            .collect::<Vec<_>>(),
        "an NZB of no files reads, and no trim of it succeeds",
    );
}

#[test]
fn a_dangling_ampersand_never_fails_the_parse() {
    let body = b"<nzb><head><meta type=\"title\">Salt & Iron</meta></head>\
<file subject=\"&quot;Salt & Iron.flac&quot;\"><segments><segment>s&1@news.example.invalid</segment></segments></file>\
<file subject=\"&quot;ok.flac&quot;\"><segments/></file></nzb>";

    assert_eq!(
        vec![false, true],
        named(body, &["Salt & Iron.flac", "ok.flac"]),
        "a subject with a lone ampersand names no file; the NZB still reads",
    );
}

#[test]
fn markup_broken_after_the_root_is_malformed_and_a_body_with_another_root_is_not_an_nzb() {
    let bodies: [&[u8]; 5] = [
        b"<nzb><file subject=\"x\">",
        b"<nzb></nzbx>",
        b"<nzb><file></nzb>",
        b"<html><nzb></nzb></html>",
        b"",
    ];

    assert_eq!(
        vec![
            "malformed",
            "malformed",
            "malformed",
            "not an NZB",
            "not an NZB"
        ],
        bodies.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
        "only a body rooted at <nzb> is malformed",
    );
}

#[test]
fn a_malformed_nzb_names_what_breaks_and_where() {
    let bodies: [&[u8]; 3] = [
        b"<nzb><file subject=\"x\">",
        b"<nzb></nzbx>",
        b"<nzb><head><file/></head></nzb>",
    ];

    assert_eq!(
        vec![
            "the NZB breaks at byte 23: it ends before </nzb>",
            "the NZB breaks at byte 5: its markup does not read (ill-formed document: \
                 expected `</nzb>`, but `</nzbx>` was found)",
            "the NZB breaks at byte 11: a file element is not a lowercase, unprefixed child \
                 of <nzb>",
        ],
        bodies
            .iter()
            .map(|body| Nzb::parse(body)
                .map_or_else(|unreadable| unreadable.to_string(), |_nzb| String::new()))
            .collect::<Vec<_>>(),
        "each refusal names what breaks and its byte offset",
    );
}

#[test]
fn a_malformed_nzb_s_refusal_reason_stays_bounded() {
    let name = "a".repeat(1 << 20);
    let bodies = [format!("<nzb><{name}></nzb>"), format!("<nzb></{name}>")];

    let reasons: Vec<(usize, bool)> = bodies
        .iter()
        .map(|body| match Nzb::parse(body.as_bytes()) {
            Err(malformed @ Unreadable::Malformed { .. }) => {
                let reason = malformed.to_string();
                (reason.chars().count(), reason.contains('…'))
            }
            Err(Unreadable::NotAnNzb { .. }) | Ok(_) => (usize::MAX, false),
        })
        .collect();

    assert!(
        reasons
            .iter()
            .all(|(length, marked)| *length <= 512 && *marked),
        "a 1 MiB element name in an indexer's NZB gives refusal reasons of (characters, cut \
             marked) {reasons:?}, not at most 512 characters with the cut marked",
    );
}

#[test]
fn parse_accepts_the_captured_nzbs() {
    let bom_prefixed = [b"\xEF\xBB\xBF".as_slice(), CAPTURED_NZBS[0]].concat();
    let bodies = [
        CAPTURED_NZBS[0],
        CAPTURED_NZBS[1],
        CAPTURED_NZBS[2],
        CAPTURED_NZBS[3],
        bom_prefixed.as_slice(),
    ];

    assert_eq!(
        vec![true; bodies.len()],
        bodies
            .iter()
            .map(|body| Nzb::parse(body).is_ok())
            .collect::<Vec<_>>(),
        "each captured NZB reads, behind a UTF-8 byte-order mark too",
    );
}

#[test]
fn parse_refuses_other_bodies() {
    let refused: [&[u8]; 6] = [
        include_bytes!("../../tests/fixtures/nzb/bad.nzb"),
        b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<error code=\"100\" description=\"Incorrect user credentials\"/>",
        b"<!doctype html><html><body><nzb></nzb></body></html>",
        b"d8:announce3:foo4:infod6:lengthi1e4:name1:xee",
        b"",
        b"<?xml version=\"1.0\"?><nzbfoo></nzbfoo>",
    ];

    assert_eq!(
        vec!["not an NZB"; refused.len()],
        refused.iter().map(|body| verdict(body)).collect::<Vec<_>>(),
        "plain text, a newznab error, an HTML page, a torrent, an empty body and a root \
             merely starting with nzb are not NZBs",
    );
}

#[test]
fn a_whole_upload_is_the_fetched_nzb_unread() {
    let broken = b"<nzb><file subject=\"&quot;a.mkv&quot;\">";

    assert!(
        matches!(
            nzb_link(Some(broken))
                .map(|release| NzbUpload::of(release, TITLE, &FileSelection::Whole)),
            Some(Ok(upload)) if upload.nzb.as_ref() == broken
        ),
        "a whole upload is the fetched bytes, even an NZB that does not read",
    );
}

#[test]
fn an_upload_of_an_nzb_link_without_its_bytes_or_of_another_release_is_rejected() {
    let releases = [
        (nzb_link(None), NZB_WITHOUT_CONTENT),
        (
            Some(ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned())),
            NOT_AN_NZB,
        ),
        (
            Some(ReleaseUrl::PeerFolder {
                peer: "peer".to_owned(),
                remote_dir: "Album".to_owned(),
            }),
            NOT_AN_NZB,
        ),
    ];

    for (release, expected) in releases {
        assert!(
            matches!(
                release.map(|release| NzbUpload::of(release, TITLE, &FileSelection::Whole)),
                Some(Err(DownloadError::Rejected { reason })) if reason == expected
            ),
            "rejected as {expected:?}",
        );
    }
}

#[test]
fn an_only_upload_of_an_nzb_that_does_not_read_or_lacks_the_file_refuses_the_copy() {
    let only = FileSelection::Only(WantedFiles::one("a.mkv".to_owned()));
    let bodies: [&'static [u8]; 2] = [b"<nzb><file subject=\"&quot;a.mkv&quot;\">", b"<nzb/>"];

    for body in bodies {
        assert!(
            matches!(
                nzb_link(Some(body)).map(|release| NzbUpload::of(release, TITLE, &only)),
                Some(Err(DownloadError::CopyRefused {
                    fault: CopyFault::Release,
                    ..
                }))
            ),
            "the copy is refused as the release's fault",
        );
    }
}

fn nzb_link(content: Option<&'static [u8]>) -> Option<ReleaseUrl> {
    Url::parse("https://indexer.example.invalid/getnzb/1.nzb")
        .ok()
        .map(|url| ReleaseUrl::NzbFile {
            url,
            content: content.map(Bytes::from_static),
        })
}

fn verdict(body: &[u8]) -> &'static str {
    match Nzb::parse(body) {
        Ok(_nzb) => "an NZB",
        Err(Unreadable::NotAnNzb { .. }) => "not an NZB",
        Err(Unreadable::Malformed { .. }) => "malformed",
    }
}

fn trimmed(body: &[u8], names: &[&str]) -> Option<Bytes> {
    WantedFiles::new(names.iter().map(|name| (*name).to_owned()).collect())
        .and_then(|wanted| Nzb::parse(body).ok().and_then(|nzb| nzb.keeping(&wanted)))
}

fn named(body: &[u8], names: &[&str]) -> Vec<bool> {
    names
        .iter()
        .map(|name| trimmed(body, &[name]).is_some())
        .collect()
}

fn others<'name>(all: &[&'name str], kept: &[&str]) -> Vec<&'name str> {
    all.iter()
        .copied()
        .filter(|name| !kept.contains(name))
        .collect()
}

fn without(body: &[u8], names: &[&str]) -> Option<Vec<u8>> {
    names
        .iter()
        .map(|name| file_span(body, name))
        .collect::<Option<Vec<_>>>()
        .map(|mut spans| {
            spans.sort_by_key(|span| span.start);
            let (mut kept, tail) = spans
                .iter()
                .fold((Vec::new(), 0), |(mut kept, from), span| {
                    kept.extend_from_slice(&body[from..span.start]);
                    (kept, span.end)
                });
            kept.extend_from_slice(&body[tail..]);
            kept
        })
}

fn file_span(body: &[u8], name: &str) -> Option<Range<usize>> {
    let quoted = format!("&quot;{}&quot;", name.replace('&', "&amp;"));
    find(body, quoted.as_bytes(), 0).and_then(|at| {
        body[..at]
            .windows(b"<file".len())
            .rposition(|window| window == b"<file")
            .zip(find(body, b"</file>", at))
            .map(|(start, end)| start..end + b"</file>".len())
    })
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)
        .and_then(|rest| {
            rest.windows(needle.len())
                .position(|window| window == needle)
        })
        .map(|at| from + at)
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn nzb_of(attributes: &[&str]) -> Vec<u8> {
    let files = attributes
        .iter()
        .map(|attributes| {
            format!(
                "<file poster=\"p@example.invalid\" {attributes}><segments>\
                     <segment bytes=\"1\" number=\"1\">s@news.example.invalid</segment>\
                     </segments></file>"
            )
        })
        .collect::<Vec<_>>()
        .concat();
    format!("<?xml version=\"1.0\"?><nzb>{files}</nzb>").into_bytes()
}
