//! Audio-codec dimension for a release.

use core::fmt;

/// Audio codec identified in a release name.
///
/// Object-based metadata extensions (Atmos, DTS:X) are kept as their own
/// variants when no underlying carrier codec is identifiable — when both
/// are present in the source tag (e.g. `DDP5.1.Atmos`), the parser
/// records the carrier (`Eac3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AudioCodec {
    Aac,
    /// Dolby Digital (AC-3).
    Ac3,
    /// Dolby Digital Plus (E-AC-3 / DDP).
    Eac3,
    /// DTS (Coherent Acoustics).
    Dts,
    /// DTS-HD High Resolution.
    DtsHd,
    /// DTS-HD Master Audio (lossless).
    DtsHdMa,
    /// DTS:X (object-based extension).
    DtsX,
    /// Dolby TrueHD (lossless).
    TrueHd,
    /// Dolby Atmos as a standalone tag (no carrier codec identifiable).
    Atmos,
    /// FLAC (lossless).
    Flac,
    Mp3,
    Opus,
    /// Linear PCM (uncompressed).
    Pcm,
    /// Apple Lossless.
    Alac,
    /// Ogg Vorbis.
    Vorbis,
    /// Monkey's Audio (APE), a format cider never imports.
    Ape,
    /// WavPack, a format cider never imports.
    WavPack,
    /// DSD (DSF, DFF), a format cider never imports.
    Dsd,
    /// AIFF, a format cider never imports.
    Aiff,
}

impl AudioCodec {
    const STR_AAC: &'static str = "AAC";
    const STR_AC3: &'static str = "AC3";
    const STR_EAC3: &'static str = "E-AC-3";
    const STR_DTS: &'static str = "DTS";
    const STR_DTS_HD: &'static str = "DTS-HD";
    const STR_DTS_HD_MA: &'static str = "DTS-HD MA";
    const STR_DTS_X: &'static str = "DTS:X";
    const STR_TRUEHD: &'static str = "TrueHD";
    const STR_ATMOS: &'static str = "Atmos";
    const STR_FLAC: &'static str = "FLAC";
    const STR_MP3: &'static str = "MP3";
    const STR_OPUS: &'static str = "Opus";
    const STR_PCM: &'static str = "PCM";
    const STR_ALAC: &'static str = "ALAC";
    const STR_VORBIS: &'static str = "Vorbis";
    const STR_APE: &'static str = "APE";
    const STR_WAVPACK: &'static str = "WavPack";
    const STR_DSD: &'static str = "DSD";
    const STR_AIFF: &'static str = "AIFF";

    /// Canonical display string for this codec.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aac => Self::STR_AAC,
            Self::Ac3 => Self::STR_AC3,
            Self::Eac3 => Self::STR_EAC3,
            Self::Dts => Self::STR_DTS,
            Self::DtsHd => Self::STR_DTS_HD,
            Self::DtsHdMa => Self::STR_DTS_HD_MA,
            Self::DtsX => Self::STR_DTS_X,
            Self::TrueHd => Self::STR_TRUEHD,
            Self::Atmos => Self::STR_ATMOS,
            Self::Flac => Self::STR_FLAC,
            Self::Mp3 => Self::STR_MP3,
            Self::Opus => Self::STR_OPUS,
            Self::Pcm => Self::STR_PCM,
            Self::Alac => Self::STR_ALAC,
            Self::Vorbis => Self::STR_VORBIS,
            Self::Ape => Self::STR_APE,
            Self::WavPack => Self::STR_WAVPACK,
            Self::Dsd => Self::STR_DSD,
            Self::Aiff => Self::STR_AIFF,
        }
    }

    /// Whether this names a music file format cider never downloads or imports
    /// (APE, WavPack, DSD, AIFF).
    #[must_use]
    pub const fn is_unimportable_music_format(self) -> bool {
        matches!(self, Self::Ape | Self::WavPack | Self::Dsd | Self::Aiff)
    }
}

impl fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod test {
    use super::AudioCodec;

    #[test]
    fn display_canonical_form() {
        assert_eq!("AAC", AudioCodec::Aac.to_string());
        assert_eq!("E-AC-3", AudioCodec::Eac3.to_string());
        assert_eq!("DTS-HD MA", AudioCodec::DtsHdMa.to_string());
        assert_eq!("Atmos", AudioCodec::Atmos.to_string());
    }

    #[test]
    fn as_str_matches_display_for_every_variant() {
        for c in [
            AudioCodec::Aac,
            AudioCodec::Ac3,
            AudioCodec::Eac3,
            AudioCodec::Dts,
            AudioCodec::DtsHd,
            AudioCodec::DtsHdMa,
            AudioCodec::DtsX,
            AudioCodec::TrueHd,
            AudioCodec::Atmos,
            AudioCodec::Flac,
            AudioCodec::Mp3,
            AudioCodec::Opus,
            AudioCodec::Pcm,
            AudioCodec::Alac,
            AudioCodec::Vorbis,
            AudioCodec::Ape,
            AudioCodec::WavPack,
            AudioCodec::Dsd,
            AudioCodec::Aiff,
        ] {
            assert_eq!(c.as_str(), c.to_string());
        }
    }
}
