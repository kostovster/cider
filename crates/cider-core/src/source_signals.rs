//! Protocol-neutral source-ranking signals.
//!
//! Soulseek search results carry no seeders / proper / repack, so the
//! torrent tie-break (seeders → published_at) would degenerate to arbitrary
//! ordering. [`SourceSignals`] carries the per-peer metadata a Soulseek
//! response reports instead, letting a scorer order candidates by a
//! source-aware tie-break without teaching it any slskd-specific shape.
//! Torrent indexers leave it absent.

/// Protocol-neutral ranking signals reported per search result.
///
/// Populated from the responding peer's metadata on a Soulseek (slskd)
/// search response — one value per candidate release. Absent for torrent
/// indexers, which rank on seeders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceSignals {
    /// Whether the peer currently has a free upload slot — a download can
    /// start immediately rather than entering the peer's remote queue.
    pub free_slot: bool,
    /// The peer's reported average upload speed, in bytes per second.
    pub avg_speed_bps: u32,
    /// How many transfers are already queued on the peer ahead of a new
    /// request; lower is better.
    pub queue_len: u32,
}
