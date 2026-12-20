//! Checks of a fetched release file: a cookie tracker's `.torrent` shape
//! ([`crate::Grabbable`]) and a newznab error reply in place of an `.nzb`.
//!
//! A cookie tracker's `.torrent` download sits behind the same session as its
//! search results: a logged-out request returns the HTML login page with a
//! `200 OK` rather than the file.
//!
//! A newznab indexer answers an `.nzb` request it refuses (bad credentials, an
//! exhausted grab limit) with a `200` XML error document instead of the file.
//!
//! Response bodies reaching here are already content-decoded: the shared
//! `cider-http` client enables `gzip`, so reqwest transparently inflates a
//! compressed response before the adapter reads it.

use std::borrow::Cow;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::QName;
use quick_xml::reader::Reader;

use crate::trackers::markup;

// A BitTorrent metainfo file is a single top-level bencoded dictionary, so its first byte is always ASCII `d` (0x64).
const BENCODE_DICT_MARKER: u8 = b'd';

// Requiring it rejects a bencoded *error* dict (e.g. `d14:failure reason…e`) some trackers return with a `200`, which begins with `d` but is not a torrent.
const TORRENT_INFO_MARKER: &[u8] = b"4:info";

// The scan is bounded so a large non-torrent body cannot cost a full linear search.
const INFO_MARKER_SCAN_LIMIT: usize = 64 * 1024;

const NEWZNAB_ERROR_ROOT: &[u8] = b"error";
const NEWZNAB_ERROR_CODE: &[u8] = b"code";
const NEWZNAB_ERROR_DESCRIPTION: &[u8] = b"description";

/// A newznab API error reply, `<error code="…" description="…"/>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewznabErrorReply {
    /// The newznab error code, verbatim (`100` is incorrect credentials).
    pub code: String,
    /// The indexer's description of the error, its character references
    /// resolved as `trackers::resolve_references` resolves them.
    pub description: String,
}

/// Whether `body` is a bencoded `.torrent` file rather than an HTML page or a
/// bencoded error dict.
///
/// The check is on the **first byte** with no leading-whitespace
/// skip (a real `.torrent` has none, and skipping it would let a
/// whitespace-then-`d` fragment masquerade as a torrent). An empty body is not a torrent.
#[must_use]
pub fn looks_like_torrent(body: &[u8]) -> bool {
    let starts_dict = body.first() == Some(&BENCODE_DICT_MARKER);
    let scan = &body[..body.len().min(INFO_MARKER_SCAN_LIMIT)];
    starts_dict
        && scan
            .windows(TORRENT_INFO_MARKER.len())
            .any(|window| window == TORRENT_INFO_MARKER)
}

/// The newznab error reply `body` carries.
///
/// `None` when its root element is not an `<error>` with both a `code` and a
/// `description` attribute. The root may sit behind a byte-order mark and an
/// XML prolog.
#[must_use]
pub fn newznab_error(body: &[u8]) -> Option<NewznabErrorReply> {
    root_element(body)
        .filter(|root| root.name() == QName(NEWZNAB_ERROR_ROOT))
        .and_then(|root| {
            attribute(&root, NEWZNAB_ERROR_CODE)
                .zip(attribute(&root, NEWZNAB_ERROR_DESCRIPTION))
                .map(|(code, description)| NewznabErrorReply { code, description })
        })
}

/// Whether a `200 OK` grab body is the tracker's login wall rather than the
/// `.torrent` file.
///
/// A body that bencodes as a torrent ([`looks_like_torrent`]) is the file and
/// never a login wall.
#[must_use]
pub fn is_login_wall<F>(body: &[u8], is_logged_out_html: F) -> bool
where
    F: FnOnce(&str) -> bool,
{
    if looks_like_torrent(body) {
        false
    } else {
        is_logged_out_html(&String::from_utf8_lossy(body))
    }
}

/// The value of `element`'s `key` attribute, its character references
/// resolved as `trackers::resolve_references` resolves them; `None` when the
/// attribute is absent or its value is not UTF-8. Whitespace in the value,
/// tabs and line breaks included, is kept as written.
#[must_use]
pub fn attribute(element: &BytesStart<'_>, key: &[u8]) -> Option<String> {
    element
        .attributes()
        .filter_map(Result::ok)
        .find(|attribute| attribute.key == QName(key))
        .and_then(|attribute| {
            str::from_utf8(&attribute.value)
                .ok()
                .map(markup::resolve_references)
                .map(Cow::into_owned)
        })
}

/// The root element of `body`, behind an optional byte-order mark, XML
/// declaration, comments, processing instructions, document type declaration
/// and whitespace; `None` when other text, malformed markup or the end of the
/// body comes first.
#[must_use]
pub fn root_element(body: &[u8]) -> Option<BytesStart<'_>> {
    let mut reader = Reader::from_reader(body);
    loop {
        match reader.read_event() {
            Ok(Event::Start(root) | Event::Empty(root)) => break Some(root),
            Ok(Event::Decl(_) | Event::PI(_) | Event::Comment(_) | Event::DocType(_)) => {}
            Ok(Event::Text(text)) if text.iter().all(u8::is_ascii_whitespace) => {}
            Ok(_) | Err(_) => break None,
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{NewznabErrorReply, is_login_wall, looks_like_torrent, newznab_error};

    const TORRENT: &[u8] = b"d8:announce3:foo4:infod6:lengthi1e4:name1:xee";
    const NEWZNAB_ERROR: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Incorrect user credentials"/>"#;

    #[test]
    fn a_bencode_dict_with_info_looks_like_a_torrent() {
        assert!(looks_like_torrent(TORRENT));
    }

    #[test]
    fn html_does_not_look_like_a_torrent() {
        assert!(!looks_like_torrent(b"<!doctype html><html></html>"));
    }

    #[test]
    fn leading_whitespace_html_does_not_look_like_a_torrent() {
        assert!(!looks_like_torrent(b"   <html>d</html>"));
    }

    #[test]
    fn a_bencoded_failure_dict_is_not_a_torrent() {
        assert!(!looks_like_torrent(b"d14:failure reason13:not logged ine"));
    }

    #[test]
    fn an_empty_body_does_not_look_like_a_torrent() {
        assert!(!looks_like_torrent(b""));
    }

    #[test]
    fn a_lone_d_byte_is_not_a_torrent() {
        assert!(!looks_like_torrent(b"d"));
    }

    #[test]
    fn a_torrent_body_is_never_a_login_wall() {
        assert!(!is_login_wall(TORRENT, |_html| panic!(
            "the html check must not run on a torrent body"
        )));
    }

    #[test]
    fn a_non_torrent_body_consults_the_html_check() {
        assert!(is_login_wall(b"<html>login</html>", |html| html.contains("login")));
        assert!(!is_login_wall(b"<html>welcome</html>", |html| html.contains("login")));
    }

    #[test]
    fn a_newznab_error_is_read_behind_an_xml_prolog() {
        assert_eq!(
            Some(NewznabErrorReply {
                code: "100".to_owned(),
                description: "Incorrect user credentials".to_owned(),
            }),
            newznab_error(NEWZNAB_ERROR)
        );
    }

    #[test]
    fn a_newznab_error_keeps_an_unknown_entity_in_its_description() {
        assert_eq!(
            Some(NewznabErrorReply {
                code: "100".to_owned(),
                description: "Incorrect &bogus; credentials".to_owned(),
            }),
            newznab_error(br#"<error code="100" description="Incorrect &bogus; credentials"/>"#),
            "an unknown entity in the description is kept as written"
        );
    }

    #[test]
    fn a_newznab_error_needs_a_utf8_description() {
        assert_eq!(
            None,
            newznab_error(b"<error code=\"100\" description=\"Bad \xff key\"/>"),
            "a description that is not UTF-8 reads as absent, so the body is no error reply"
        );
        assert_eq!(
            Some(NewznabErrorReply {
                code: "100".to_owned(),
                description: "Bad key".to_owned(),
            }),
            newznab_error(b"<error code=\"100\" description=\"Bad key\" x=\"\xff\"/>"),
            "a byte that is not UTF-8 outside the description leaves the reply readable"
        );
    }

    #[test]
    fn an_nzb_is_not_a_newznab_error() {
        let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
 <file poster="test@example.invalid" date="1700000000" subject="Movie [1/1] - &quot;movie.mkv&quot; yEnc (1/1) 4096">
  <groups><group>alt.binaries.test</group></groups>
  <segments><segment bytes="4400" number="1">ok-1@news.test</segment></segments>
 </file>
</nzb>"#;
        assert_eq!(
            None,
            newznab_error(body),
            "an NZB is no newznab error reply"
        );
    }
}
