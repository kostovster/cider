//! A raw search result returned by an indexer.
//!
//! It names no indexer: the [`crate::Indexer`] that returned it carries that
//! identity.

use std::collections::BTreeSet;

use cider_core::{AudioAttributes, ImdbId, IndexerCategory, ReleaseProtocol, SourceSignals};
use jiff::Timestamp;
use url::Url;

/// A single release as reported by an indexer, before parsing, scoring,
/// or matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Raw release title / filename from the indexer.
    pub title: String,
    /// Magnet URI, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: Url,
    /// The network the release is downloaded over.
    pub protocol: ReleaseProtocol,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reports it.
    pub seeders: Option<u32>,
    /// Leecher count, when the tracker reports it.
    pub leechers: Option<u32>,
    /// Publication time as reported by the tracker.
    pub published_at: Timestamp,
    /// Canonicalised categories this release belongs to.
    pub categories: BTreeSet<IndexerCategory>,
    /// Protocol-neutral source ranking signals (Soulseek peers), when the
    /// indexer reports them; `None` for torrent indexers.
    pub source_signals: Option<SourceSignals>,
    /// Per-file audio attributes (bitrate / bit depth / sample rate) when the
    /// indexer reports them, for the album matcher's format-tier fallback;
    /// `None` for torrent indexers (their tier is parsed from the title).
    pub audio: Option<AudioAttributes>,
    /// The IMDb title the indexer tagged this release with, when it supplies
    /// one. An uploader's or indexer's claim, not a verified identity: the
    /// movie acceptance predicate reads a mismatch as evidence the release is
    /// another film, never a match as proof it is this one.
    pub imdb_id: Option<ImdbId>,
}
