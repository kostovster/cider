//! Parse an Internet Archive `advancedsearch.php` JSON response into typed
//! [`Release`] rows and translate IA `mediatype` strings to canonical
//! [`IndexerCategory`] values.
//!
//! The response is `{ "response": { "docs": [ ... ] } }`. Each doc carries
//! `identifier`, `title`, `mediatype`, `item_size` (bytes), `downloads`,
//! `btih`, and `publicdate` (ISO 8601). The download target is the item's
//! `_archive.torrent` URL, resolved against the configured base URL. IA
//! reports no swarm stats, so the YAML hardcodes seeders/leechers to `1`;
//! this adapter mirrors that.

use std::collections::BTreeSet;

use cider_core::{IndexerCategory, ReleaseProtocol};
use jiff::Timestamp;
use serde::Deserialize;
use url::Url;

use crate::error::{ParseErrorKind, ParseFailure};
use crate::release::Release;

// The YAML hardcodes `seeders: 1` / `leechers: 1` since IA exposes no swarm metrics.
const SYNTHETIC_PEERS: u32 = 1;
// Upper bound (in characters) on the upstream error text surfaced in a parse error, so a verbose or hostile error body cannot bloat the log line.
const MAX_UPSTREAM_ERROR_LEN: usize = 200;
const TRUNCATION_MARKER: &str = "...";

#[derive(Debug, Deserialize)]
struct SearchResponse {
    response: ResponseBody,
}

#[derive(Debug, Deserialize)]
struct ResponseBody {
    #[serde(default)]
    docs: Vec<Doc>,
}

// IA answers `200 OK` with `{"error": "..."}` (and no `response` field) when its Elasticsearch backend rejects the `q` query.
#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: String,
}

#[derive(Debug, Deserialize)]
struct Doc {
    identifier: String,
    title: Option<String>,
    mediatype: Option<String>,
    item_size: Option<u64>,
    publicdate: Option<String>,
}

impl Doc {
    fn into_release(self, base_url: &Url) -> Option<Release> {
        let size_bytes = self.item_size?;
        let published_at = self.publicdate.as_deref().and_then(parse_iso8601)?;
        let download_url = torrent_url(base_url, &self.identifier)?;
        let mut categories = BTreeSet::new();
        if let Some(category) = self
            .mediatype
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(canonical_category)
        {
            categories.insert(category);
        }
        let title = self
            .title
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| self.identifier.clone());
        Some(Release {
            title,
            download_url,
            protocol: ReleaseProtocol::Torrent,
            size_bytes,
            seeders: Some(SYNTHETIC_PEERS),
            leechers: Some(SYNTHETIC_PEERS),
            published_at,
            categories,
            source_signals: None,
            audio: None,
            imdb_id: None,
        })
    }
}

/// Parse an IA advancedsearch JSON body into release rows. A doc missing a
/// mandatory field is skipped; an empty `docs` array yields an empty vector.
///
/// # Errors
/// Returns a [`ParseErrorKind::InvalidValue`] detail when the body is not the
/// expected advancedsearch envelope — the bounded upstream error text when IA
/// answered with its `{"error": ...}` shape, otherwise the serde detail.
pub fn releases(body: &str, base_url: &Url) -> Result<Vec<Release>, ParseFailure> {
    serde_json::from_str::<SearchResponse>(body)
        .map(|parsed| {
            parsed
                .response
                .docs
                .into_iter()
                .filter_map(|doc| doc.into_release(base_url))
                .collect()
        })
        .map_err(|err| parse_failure(body, &err))
}

fn parse_failure(body: &str, envelope_err: &serde_json::Error) -> ParseFailure {
    serde_json::from_str::<ErrorEnvelope>(body).map_or_else(
        |_shape| ParseFailure {
            detail: envelope_err.to_string(),
            kind: ParseErrorKind::InvalidValue,
        },
        |envelope| ParseFailure {
            detail: format!(
                "archive.org rejected the query: {}",
                bounded(&envelope.error)
            ),
            kind: ParseErrorKind::InvalidValue,
        },
    )
}

fn bounded(text: &str) -> String {
    match text.char_indices().nth(MAX_UPSTREAM_ERROR_LEN) {
        Some((boundary, _)) => format!("{}{TRUNCATION_MARKER}", &text[..boundary]),
        None => text.to_owned(),
    }
}

fn torrent_url(base_url: &Url, identifier: &str) -> Option<Url> {
    if identifier.is_empty() {
        return None;
    }
    base_url
        .join(&format!(
            "download/{identifier}/{identifier}_archive.torrent"
        ))
        .ok()
}

fn parse_iso8601(raw: &str) -> Option<Timestamp> {
    raw.trim().parse::<Timestamp>().ok()
}

fn canonical_category(mediatype: &str) -> IndexerCategory {
    const MEDIATYPE_MOVIES: &str = "movies";
    const MEDIATYPE_AUDIO: &str = "audio";
    const MEDIATYPE_ETREE: &str = "etree";
    const MEDIATYPE_TEXTS: &str = "texts";
    // Newznab code for the books bucket IA `texts` items fall into.
    const CODE_BOOKS: u16 = 7000;
    // Newznab code for the generic "other" bucket.
    const CODE_OTHER: u16 = 8000;
    match mediatype {
        MEDIATYPE_MOVIES => IndexerCategory::MoviesHD,
        MEDIATYPE_AUDIO | MEDIATYPE_ETREE => IndexerCategory::MusicMP3,
        MEDIATYPE_TEXTS => IndexerCategory::Other(CODE_BOOKS),
        _ => IndexerCategory::Other(CODE_OTHER),
    }
}

/// The IA `mediatype` token to request for a canonical category, used to
/// build the query's `mediatype:(...)` clause. Categories with no IA
/// equivalent return `None` and are simply not constrained on.
pub fn mediatype_for(category: IndexerCategory) -> Option<&'static str> {
    match category {
        IndexerCategory::MoviesHD
        | IndexerCategory::MoviesUHD
        | IndexerCategory::MoviesBluray
        | IndexerCategory::MoviesForeign
        | IndexerCategory::TVHD
        | IndexerCategory::TVUHD
        | IndexerCategory::TVAnime => Some("movies"),
        IndexerCategory::MusicMP3 | IndexerCategory::MusicLossless => Some("audio"),
        IndexerCategory::Other(_) => None,
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{IndexerCategory, ReleaseProtocol};
    use jiff::Timestamp;
    use url::Url;

    use super::{canonical_category, mediatype_for, releases};
    use crate::error::ParseErrorKind;

    fn base() -> Url {
        Url::parse("https://archive.org/").expect("base url")
    }

    const TWO_DOCS: &str = r#"{"response":{"numFound":2,"docs":[
        {"identifier":"ubuntu-2004","title":"Ubuntu 20.04 Desktop","mediatype":"movies","item_size":2888490240,"downloads":42,"btih":"ABC","publicdate":"2021-10-25T16:44:43Z"},
        {"identifier":"some-album","title":"Some Album","mediatype":"audio","item_size":104857600,"downloads":7,"publicdate":"2020-01-01T00:00:00Z"}
    ]}}"#;

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }

    fn published(publicdate: &str) -> Option<Timestamp> {
        let body = format!(
            r#"{{"response":{{"docs":[{{"identifier":"x","title":"x","mediatype":"movies","item_size":1,"publicdate":"{publicdate}"}}]}}}}"#
        );
        releases(&body, &base())
            .expect("valid envelope")
            .first()
            .map(|release| release.published_at)
    }

    #[test]
    fn a_publicdate_reads_as_the_instant_it_names_or_drops_its_doc() {
        assert_eq!(
            [
                Some("2021-10-25T16:44:43Z"),
                Some("2021-10-25T16:44:43Z"),
                Some("2021-10-25T16:44:43Z"),
                Some("2021-10-25T16:44:43.250Z"),
                None,
                None,
                Some("2021-10-25T16:44:43Z"),
            ]
            .map(|expected| expected.map(instant)),
            [
                "2021-10-25T16:44:43Z",
                " 2021-10-25T16:44:43Z ",
                "2021-10-25T18:44:43+02:00",
                "2021-10-25T16:44:43.25Z",
                "2021-10-25",
                "2021-10-25T16:44:43",
                "2021-10-25T16:44:43+0000",
            ]
            .map(published),
        );
    }

    #[test]
    fn parses_docs_into_releases() {
        let parsed = releases(TWO_DOCS, &base()).expect("valid envelope");
        assert_eq!(2, parsed.len());
        let first = &parsed[0];
        assert_eq!("Ubuntu 20.04 Desktop", first.title);
        assert_eq!(2_888_490_240, first.size_bytes);
        assert_eq!(Some(1), first.seeders);
        assert_eq!(
            "https://archive.org/download/ubuntu-2004/ubuntu-2004_archive.torrent",
            first.download_url.as_str()
        );
        assert!(first.categories.contains(&IndexerCategory::MoviesHD));
        assert!(parsed[1].categories.contains(&IndexerCategory::MusicMP3));
        assert_eq!(
            ReleaseProtocol::Torrent,
            first.protocol,
            "an Internet Archive release is a torrent"
        );
    }

    #[test]
    fn empty_docs_is_not_an_error() {
        let parsed =
            releases(r#"{"response":{"numFound":0,"docs":[]}}"#, &base()).expect("valid envelope");
        assert!(parsed.is_empty());
    }

    #[test]
    fn doc_missing_size_is_skipped() {
        let body = r#"{"response":{"docs":[{"identifier":"x","title":"x","mediatype":"movies","publicdate":"2020-01-01T00:00:00Z"}]}}"#;
        let parsed = releases(body, &base()).expect("valid envelope");
        assert!(parsed.is_empty());
    }

    #[test]
    fn non_envelope_body_is_invalid_value() {
        let err = releases("[]", &base()).expect_err("array is not the envelope");
        assert_eq!(ParseErrorKind::InvalidValue, err.kind);
    }

    #[test]
    fn error_envelope_surfaces_the_upstream_message() {
        // IA rejects an unescaped-special query with a 200 + `{"error": ...}`
        // body; the detail must name that cause, not the serde "missing field".
        let body = r#"{"error":"[BACKEND_ERROR] Invalid or no response from Elasticsearch"}"#;
        let err = releases(body, &base()).expect_err("error envelope is not the response envelope");
        assert_eq!(ParseErrorKind::InvalidValue, err.kind);
        assert!(
            err.detail
                .contains("[BACKEND_ERROR] Invalid or no response from Elasticsearch"),
            "detail must carry the upstream error text, got: {}",
            err.detail,
        );
        assert!(
            !err.detail.contains("missing field"),
            "detail must not be the raw serde message, got: {}",
            err.detail,
        );
    }

    #[test]
    fn oversized_upstream_error_is_bounded() {
        let body = format!(r#"{{"error":"{}"}}"#, "x".repeat(1000));
        let err = releases(&body, &base()).expect_err("error envelope");
        assert!(
            err.detail.chars().count() < 300,
            "upstream error text must be bounded, got {} chars",
            err.detail.chars().count(),
        );
        assert!(
            err.detail.ends_with("..."),
            "a truncated detail carries the marker, got: {}",
            err.detail
        );
    }

    #[test]
    fn mediatype_maps_both_ways() {
        assert_eq!(IndexerCategory::MoviesHD, canonical_category("movies"));
        assert_eq!(IndexerCategory::MusicMP3, canonical_category("etree"));
        assert_eq!(Some("movies"), mediatype_for(IndexerCategory::TVHD));
        assert_eq!(Some("audio"), mediatype_for(IndexerCategory::MusicLossless));
        assert_eq!(None, mediatype_for(IndexerCategory::Other(8000)));
    }
}
