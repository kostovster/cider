//! Parse a slskd search response into typed [`Release`] rows.
//!
//! Each file in each response becomes one raw per-file candidate. The download target is a synthetic
//! `slsk://<peer>/<remote-path>` URI, each segment percent-encoded so a
//! peer's raw Windows-style share path (backslashes and all) survives
//! verbatim as one opaque component.

use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use url::Url;

use cider_common::slsk::{SlskAddress, SlskdApplication};
use cider_core::{AudioAttributes, ReleaseProtocol, SourceSignals};

use crate::error::{ParseErrorKind, ParseFailure};
use crate::release::Release;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchDto {
    #[serde(default)]
    is_complete: bool,
    #[serde(default)]
    responses: Vec<ResponseDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResponseDto {
    #[serde(default)]
    username: String,
    #[serde(default)]
    has_free_upload_slot: bool,
    #[serde(default)]
    upload_speed: u32,
    #[serde(default)]
    queue_length: u32,
    #[serde(default)]
    files: Vec<FileDto>,
}

// A file extension alone cannot tell MP3 320 from a lower MP3.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileDto {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    bit_rate: Option<u32>,
    #[serde(default)]
    sample_rate: Option<u32>,
    #[serde(default)]
    bit_depth: Option<u32>,
    // Seconds, as the peer reported it: one peer's malformed value must not
    // fail the whole answer, so it reads as no length.
    #[serde(default, deserialize_with = "lenient_length")]
    length: Option<u32>,
}

/// Whether slskd reports this search as settled. A body that does not
/// deserialize is treated as not-settled so the poll loop keeps trying until
/// its own ceiling rather than ending early on a transient blip.
pub(super) fn is_complete(body: &str) -> bool {
    serde_json::from_str::<SearchDto>(body).is_ok_and(|dto| dto.is_complete)
}

/// Map a slskd search response body into per-file [`Release`] rows.
///
/// A file whose peer or filename is empty or holds an ASCII control character,
/// or whose assembled `slsk://` URI does not parse, is skipped (a single bad
/// row must not fail the whole response).`seeders` / `leechers` stay empty (non-torrent convention);
/// `published_at` is stamped with ingest time because slskd reports none.
///
/// # Errors
/// Returns the serde detail string with [`ParseErrorKind::InvalidValue`]
/// when the body is not the expected JSON shape.
pub(super) fn releases(body: &str) -> Result<Vec<Release>, ParseFailure> {
    let parsed: SearchDto = serde_json::from_str(body).map_err(|err| ParseFailure {
        detail: err.to_string(),
        kind: ParseErrorKind::InvalidValue,
    })?;
    let now = Timestamp::now();
    let mut releases = Vec::new();
    for response in parsed.responses {
        let signals = SourceSignals {
            free_slot: response.has_free_upload_slot,
            avg_speed_bps: response.upload_speed,
            queue_len: response.queue_length,
        };
        for file in response.files {
            let Some(download_url) = build_slsk_url(&response.username, &file.filename) else {
                continue;
            };
            let audio = AudioAttributes {
                bitrate_kbps: file.bit_rate,
                bit_depth: file.bit_depth,
                sample_rate_hz: file.sample_rate,
                length_secs: file.length,
            };
            let audio = (audio != AudioAttributes::default()).then_some(audio);
            releases.push(Release {
                categories: BTreeSet::new(),
                title: file.filename,
                download_url,
                protocol: ReleaseProtocol::Soulseek,
                size_bytes: file.size,
                seeders: None,
                leechers: None,
                published_at: now,
                source_signals: Some(signals),
                audio,
                imdb_id: None,
            });
        }
    }
    Ok(releases)
}

pub(super) fn offline_reason(body: &[u8]) -> Result<Option<String>, ParseFailure> {
    serde_json::from_slice::<SlskdApplication>(body)
        .map(|application| application.offline_reason())
        .map_err(|err| ParseFailure {
            detail: format!(
                "slskd's answer to the health check did not decode (line {}, column {})",
                err.line(),
                err.column()
            ),
            kind: ParseErrorKind::InvalidValue,
        })
}

fn lenient_length<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(|value| {
        value
            .as_u64()
            .and_then(|seconds| u32::try_from(seconds).ok())
    })
}

// The peer's case is load-bearing — Soulseek usernames are case-sensitive — so `Url::parse` must not fold it.
fn build_slsk_url(peer: &str, filename: &str) -> Option<Url> {
    Some(SlskAddress {
        peer: peer.to_owned(),
        path: filename.to_owned(),
    })
    .filter(SlskAddress::is_well_formed)
    .and_then(|address| address.file_url())
}

#[cfg(test)]
mod test;
