//! Protocol-neutral per-result audio attributes.
//!
//! Soulseek search results carry per-file wire attributes (bitrate, bit depth,
//! sample rate, length); the album matcher's format-tier fallback needs the first three: a file
//! extension alone cannot tell MP3 320 from a lower-bitrate MP3, nor a hi-res
//! lossless file from a standard one. Torrent indexers leave this absent — their
//! quality tier is parsed from the release title instead.
//!
//! `bit_depth` / `sample_rate_hz` are carried, but hi-res-vs-
//! standard lossless tiering is not implementable yet — [`crate::QualityTier`]
//! models a single `Flac` tier with no hi-res variant.

/// Per-result audio attributes, when the source reports them.
///
/// Each field is independently optional: a source may report a bitrate but not a
/// bit depth. An all-absent set is represented as `None` on the carrying result,
/// not as an all-`None` `AudioAttributes`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AudioAttributes {
    /// Bitrate in kbps (e.g. `320`) — distinguishes MP3 320 from a lower MP3.
    pub bitrate_kbps: Option<u32>,
    /// Bit depth in bits (e.g. `16`, `24`) — a `24`-bit file is a hi-res signal.
    pub bit_depth: Option<u32>,
    /// Sample rate in Hz (e.g. `44100`, `96000`).
    pub sample_rate_hz: Option<u32>,
    /// Playing length in whole seconds, as the source reports it.
    pub length_secs: Option<u32>,
}
