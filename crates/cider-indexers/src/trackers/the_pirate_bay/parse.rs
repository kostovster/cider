//! Parse an apibay JSON search response into typed [`Release`] rows and
//! map TPB native category codes to canonical [`IndexerCategory`] values.
//!
//! A query with no hits returns a single
//! sentinel object with `id == "0"` and `name == "No results returned"`;
//! that sentinel is dropped, yielding an empty result set, not an error.

use std::collections::BTreeSet;

use cider_core::{ImdbId, IndexerCategory, ReleaseProtocol};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::error::{ParseErrorKind, ParseFailure};
use crate::release::Release;

// apibay's "no results" sentinel id. A response that is exactly this one row carries no releases.
const SENTINEL_ID: &str = "0";

// apibay reports the infohash as a 40-char hex string; anything else (the sentinel's zeros aside, or a malformed row) is rejected so a bad hash never lands in a magnet URI.
const INFOHASH_HEX_LEN: usize = 40;

// Canonical public-tracker announce URLs appended to every magnet, matching the list the apibay magnet template injects so peers resolve without the apibay site.
const MAGNET_TRACKERS: [&str; 11] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://public.popcorn-tracker.org:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://explodie.org:6969/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
    "udp://tracker1.bt.moack.co.kr:80/announce",
];

pub struct Answer {
    releases: Vec<Release>,
    result_rows: usize,
}

impl Answer {
    /// Whether apibay sent result rows and none of them could be read; the
    /// no-results sentinel alone is not a result row.
    pub const fn every_row_unreadable(&self) -> bool {
        0 < self.result_rows && self.releases.is_empty()
    }
}

// One raw apibay result row. All apibay fields arrive as strings.
#[derive(Debug, Deserialize)]
struct ApibayRow {
    id: String,
    name: String,
    info_hash: String,
    size: String,
    seeders: String,
    leechers: String,
    category: String,
    added: String,
    // Read as any JSON value, so a row that omits it, nulls it or writes a non-string costs neither the row nor the response: only a string is read as an id.
    imdb: Option<Value>,
}

impl ApibayRow {
    fn into_release(self) -> Option<Release> {
        if self.id == SENTINEL_ID {
            return None;
        }
        let size_bytes = self.size.trim().parse::<u64>().ok()?;
        let published_at = self
            .added
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|secs| Timestamp::from_second(secs).ok())?;
        let download_url = magnet_for(&self.info_hash, &self.name)?;
        let mut categories = BTreeSet::new();
        if let Ok(code) = self.category.trim().parse::<u16>() {
            categories.insert(canonical_category(code));
        }
        Some(Release {
            title: normalize_title(&self.name),
            download_url,
            protocol: ReleaseProtocol::Torrent,
            size_bytes,
            seeders: self.seeders.trim().parse::<u32>().ok(),
            leechers: self.leechers.trim().parse::<u32>().ok(),
            published_at,
            categories,
            source_signals: None,
            audio: None,
            imdb_id: self
                .imdb
                .as_ref()
                .and_then(Value::as_str)
                .and_then(ImdbId::from_indexer),
        })
    }
}

/// Parse an apibay JSON array body into release rows. A row missing a
/// mandatory field is skipped; the empty sentinel yields an empty vector.
///
/// # Errors
/// Returns the serde detail string with [`ParseErrorKind::InvalidValue`]
/// when the body is not a well-formed apibay JSON array.
pub fn releases(body: &str) -> Result<Vec<Release>, ParseFailure> {
    answer(body).map(|answer| answer.releases)
}

/// # Errors
/// Fails with [`ParseErrorKind::InvalidValue`] when the body is not a
/// well-formed apibay JSON array.
pub fn answer(body: &str) -> Result<Answer, ParseFailure> {
    let rows: Vec<ApibayRow> = serde_json::from_str(body).map_err(|err| ParseFailure {
        detail: err.to_string(),
        kind: ParseErrorKind::InvalidValue,
    })?;
    let result_rows = rows.iter().filter(|row| row.id != SENTINEL_ID).count();
    Ok(Answer {
        releases: rows
            .into_iter()
            .filter_map(ApibayRow::into_release)
            .collect(),
        result_rows,
    })
}

fn magnet_for(info_hash: &str, name: &str) -> Option<Url> {
    let hash = info_hash.trim();
    if hash.len() != INFOHASH_HEX_LEN || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut magnet = format!("magnet:?xt=urn:btih:{hash}&dn={}", encode(name));
    for tracker in MAGNET_TRACKERS {
        magnet.push_str("&tr=");
        magnet.push_str(&encode(tracker));
    }
    Url::parse(&magnet).ok()
}

// apibay names and tracker URLs contain spaces, `:` and `/`, which must be escaped.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            other => {
                out.push('%');
                out.push(hex_nibble(other >> 4));
                out.push(hex_nibble(other & 0x0f));
            }
        }
    }
    out
}

// Values above 15 cannot occur because the caller masks to 4 bits.
fn hex_nibble(nibble: u8) -> char {
    char::from(match nibble {
        0..=9 => b'0' + nibble,
        _ => b'a' + (nibble - 10),
    })
}

// Apply the `thepiratebay.yml` title normalisation: collapse a trailing `- GROUP` into `-GROUP` so release-group suffixes feed `cider-parser` the way the rest of the corpus expects.
fn normalize_title(name: &str) -> String {
    let trimmed = name.trim();
    if let Some((head, group)) = trimmed.rsplit_once("- ")
        && !group.is_empty()
        && group.split_whitespace().count() == 1
    {
        return format!("{}-{group}", head.trim_end());
    }
    trimmed.to_owned()
}

fn canonical_category(code: u16) -> IndexerCategory {
    const TPB_MOVIES_HD: u16 = 207;
    const TPB_MOVIES_UHD: u16 = 211;
    const TPB_TV_HD: u16 = 208;
    const TPB_TV_UHD: u16 = 212;
    const TPB_AUDIO_FLAC: u16 = 104;
    const TPB_AUDIO_MUSIC: u16 = 101;
    match code {
        TPB_MOVIES_HD => IndexerCategory::MoviesHD,
        TPB_MOVIES_UHD => IndexerCategory::MoviesUHD,
        TPB_TV_HD => IndexerCategory::TVHD,
        TPB_TV_UHD => IndexerCategory::TVUHD,
        TPB_AUDIO_FLAC => IndexerCategory::MusicLossless,
        TPB_AUDIO_MUSIC => IndexerCategory::MusicMP3,
        other => IndexerCategory::Other(other),
    }
}

/// The TPB native code to request for a canonical category, used to build
/// the `cat` query parameter. Categories with no single TPB equivalent
/// return `None` and are simply not constrained on.
pub fn tpb_code_for(category: IndexerCategory) -> Option<u16> {
    match category {
        IndexerCategory::MoviesHD | IndexerCategory::MoviesBluray => Some(207),
        IndexerCategory::MoviesUHD => Some(211),
        IndexerCategory::TVHD => Some(208),
        IndexerCategory::TVUHD => Some(212),
        IndexerCategory::MusicLossless => Some(104),
        IndexerCategory::MusicMP3 => Some(101),
        IndexerCategory::MoviesForeign | IndexerCategory::TVAnime => None,
        IndexerCategory::Other(code) => Some(code),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{ImdbId, IndexerCategory, ReleaseProtocol};

    use super::{canonical_category, normalize_title, releases, tpb_code_for};
    use crate::error::ParseErrorKind;

    const ONE_ROW: &str = r#"[{"id":"81462446","name":"Some.Movie.2025.1080p.WEB - GROUP","info_hash":"232CD67EB3FFBD7C37BF9EC3EE887417E5AE1EE6","leechers":"3","seeders":"40","num_files":"1","size":"8554738","username":"x","added":"1734000128","status":"vip","category":"207","imdb":""}]"#;

    const SENTINEL: &str = r#"[{"id":"0","name":"No results returned","info_hash":"0000000000000000000000000000000000000000","leechers":"0","seeders":"0","num_files":"0","size":"0","username":"","added":"0","status":"member","category":"0","imdb":""}]"#;

    const MALFORMED_HASH: &str = r#"[{"id":"99","name":"Bad Hash Release 2025","info_hash":"NOTAVALIDHASH","leechers":"1","seeders":"9","num_files":"1","size":"123456","username":"x","added":"1734000128","status":"member","category":"207","imdb":""}]"#;

    #[test]
    fn parses_apibay_row_into_release() {
        let parsed = releases(ONE_ROW).expect("valid json array");
        assert_eq!(1, parsed.len());
        let release = &parsed[0];
        assert_eq!(8_554_738, release.size_bytes);
        assert_eq!(Some(40), release.seeders);
        assert_eq!(Some(3), release.leechers);
        assert!(
            release
                .download_url
                .as_str()
                .starts_with("magnet:?xt=urn:btih:232CD67EB3FFBD7C37BF9EC3EE887417E5AE1EE6")
        );
        assert!(release.categories.contains(&IndexerCategory::MoviesHD));
        assert_eq!(
            ReleaseProtocol::Torrent,
            release.protocol,
            "a Pirate Bay release is a torrent"
        );
    }

    #[test]
    fn a_set_imdb_field_is_read_onto_the_release() {
        assert_eq!(
            Some("tt40188305".to_owned()),
            imdb_of(&row_with_imdb("tt40188305"))
        );
    }

    #[test]
    fn an_unset_or_malformed_imdb_field_leaves_the_release_without_one() {
        assert_eq!(
            None,
            imdb_of(ONE_ROW),
            "apibay writes an empty string when unset"
        );
        assert_eq!(None, imdb_of(&row_with_imdb("tt33x64258")));
        assert_eq!(None, imdb_of(&row_with_imdb("not an id")));
    }

    #[test]
    fn a_non_string_imdb_field_costs_neither_its_row_nor_the_response() {
        let body = format!(
            "[{}]",
            [
                "33764258",
                r#"{"id":"tt33764258"}"#,
                "true",
                "null",
                r#""tt40188305""#,
            ]
            .map(row_with_raw_imdb)
            .join(",")
        );
        let parsed = releases(&body).expect("a non-string imdb field is no parse error");
        assert_eq!(
            vec![None, None, None, None, Some("tt40188305")],
            parsed
                .iter()
                .map(|release| release.imdb_id.as_ref().map(ImdbId::as_str))
                .collect::<Vec<_>>(),
            "every row is a release, and only the string tag is read as an id",
        );
    }

    #[test]
    fn a_row_without_an_imdb_field_is_still_a_release() {
        let body = r#"[{"id":"81462446","name":"Some.Movie.2025.1080p.WEB-GROUP","info_hash":"232CD67EB3FFBD7C37BF9EC3EE887417E5AE1EE6","leechers":"3","seeders":"40","num_files":"1","size":"8554738","username":"x","added":"1734000128","status":"vip","category":"207"}]"#;
        assert_eq!(None, imdb_of(body));
    }

    #[test]
    fn sentinel_row_yields_no_releases() {
        let parsed = releases(SENTINEL).expect("valid json array");
        assert!(parsed.is_empty());
    }

    #[test]
    fn row_with_malformed_infohash_is_dropped() {
        let parsed = releases(MALFORMED_HASH).expect("valid json array");
        assert!(parsed.is_empty());
    }

    #[test]
    fn non_array_body_is_invalid_value() {
        let err = releases("not json").expect_err("garbage must error");
        assert_eq!(ParseErrorKind::InvalidValue, err.kind);
    }

    #[test]
    fn title_group_suffix_is_collapsed() {
        assert_eq!(
            "Some.Movie.2025.1080p.WEB-GROUP",
            normalize_title("Some.Movie.2025.1080p.WEB - GROUP")
        );
        assert_eq!(
            "Plain Title No Group",
            normalize_title("Plain Title No Group")
        );
    }

    #[test]
    fn category_round_trips_known_codes() {
        assert_eq!(IndexerCategory::TVHD, canonical_category(208));
        assert_eq!(IndexerCategory::MusicLossless, canonical_category(104));
        assert_eq!(IndexerCategory::Other(699), canonical_category(699));
        assert_eq!(Some(208), tpb_code_for(IndexerCategory::TVHD));
        assert_eq!(None, tpb_code_for(IndexerCategory::TVAnime));
    }

    fn row_with_raw_imdb(imdb_json: &str) -> String {
        format!(
            r#"{{"id":"81462447","name":"The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN","info_hash":"232CD67EB3FFBD7C37BF9EC3EE887417E5AE1EE7","leechers":"3","seeders":"40","num_files":"1","size":"8554738","username":"x","added":"1734000128","status":"member","category":"207","imdb":{imdb_json}}}"#
        )
    }

    fn row_with_imdb(imdb: &str) -> String {
        format!("[{}]", row_with_raw_imdb(&format!(r#""{imdb}""#)))
    }

    fn imdb_of(body: &str) -> Option<String> {
        let parsed = releases(body).expect("valid json array");
        assert_eq!(
            1,
            parsed.len(),
            "the row itself is kept whatever its imdb field"
        );
        parsed[0].imdb_id.as_ref().map(|id| id.as_str().to_owned())
    }
}
