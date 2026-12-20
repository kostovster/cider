//! Acquisition-source dimension for a video release.

use core::fmt;

/// Where the release was sourced from. Distinct from container, codec, and
/// quality tier — those are separate enums or downstream classifications.
///
/// Variants follow scene-naming convention; `WebDl` and `WebRip` are
/// intentionally distinct (the former is a clean stream pull, the latter
/// is a re-encode of a stream capture).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// Camera recording in a theatre (lowest quality).
    Cam,
    /// Telesync — audio sourced from a tap, video still cam.
    Telesync,
    /// Telecine — film-to-digital reel transfer.
    Telecine,
    /// Workprint — unfinished pre-release cut.
    Workprint,
    /// Pre-DVD digital screener.
    DvdScr,
    /// Full DVD source (VOB/IFO).
    Dvd,
    /// DVD re-encode.
    DvdRip,
    /// High-definition broadcast capture.
    Hdtv,
    /// Public digital television capture.
    Pdtv,
    /// Standard-definition broadcast capture.
    Sdtv,
    /// Clean digital streaming pull.
    WebDl,
    /// Re-encoded streaming capture.
    WebRip,
    /// Full Blu-ray source.
    BluRay,
    /// Untranscoded Blu-ray remux (lossless video + audio passthrough).
    BluRayRemux,
    /// Re-encode of a Blu-ray (1080p tier).
    BrRip,
    /// Re-encode of a Blu-ray (sub-1080p tier or older).
    BdRip,
}

impl Source {
    const STR_CAM: &'static str = "CAM";
    const STR_TELESYNC: &'static str = "TS";
    const STR_TELECINE: &'static str = "TC";
    const STR_WORKPRINT: &'static str = "WP";
    const STR_DVDSCR: &'static str = "DVDScr";
    const STR_DVD: &'static str = "DVD";
    const STR_DVDRIP: &'static str = "DVDRip";
    const STR_HDTV: &'static str = "HDTV";
    const STR_PDTV: &'static str = "PDTV";
    const STR_SDTV: &'static str = "SDTV";
    const STR_WEBDL: &'static str = "WEB-DL";
    const STR_WEBRIP: &'static str = "WEBRip";
    const STR_BLURAY: &'static str = "BluRay";
    const STR_BLURAY_REMUX: &'static str = "BluRay Remux";
    const STR_BRRIP: &'static str = "BRRip";
    const STR_BDRIP: &'static str = "BDRip";

    /// Canonical scene-form string for this source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cam => Self::STR_CAM,
            Self::Telesync => Self::STR_TELESYNC,
            Self::Telecine => Self::STR_TELECINE,
            Self::Workprint => Self::STR_WORKPRINT,
            Self::DvdScr => Self::STR_DVDSCR,
            Self::Dvd => Self::STR_DVD,
            Self::DvdRip => Self::STR_DVDRIP,
            Self::Hdtv => Self::STR_HDTV,
            Self::Pdtv => Self::STR_PDTV,
            Self::Sdtv => Self::STR_SDTV,
            Self::WebDl => Self::STR_WEBDL,
            Self::WebRip => Self::STR_WEBRIP,
            Self::BluRay => Self::STR_BLURAY,
            Self::BluRayRemux => Self::STR_BLURAY_REMUX,
            Self::BrRip => Self::STR_BRRIP,
            Self::BdRip => Self::STR_BDRIP,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod test {
    use super::Source;

    #[test]
    fn display_canonical_form() {
        assert_eq!("CAM", Source::Cam.to_string());
        assert_eq!("WEB-DL", Source::WebDl.to_string());
        assert_eq!("BluRay", Source::BluRay.to_string());
        assert_eq!("BluRay Remux", Source::BluRayRemux.to_string());
        assert_eq!("DVDRip", Source::DvdRip.to_string());
    }

    #[test]
    fn webdl_and_webrip_are_distinct() {
        assert_ne!(Source::WebDl, Source::WebRip);
    }

    #[test]
    fn bluray_remux_is_distinct_from_bluray() {
        assert_ne!(Source::BluRay, Source::BluRayRemux);
    }

    #[test]
    fn as_str_matches_display_for_every_variant() {
        for s in [
            Source::Cam,
            Source::Telesync,
            Source::Telecine,
            Source::Workprint,
            Source::DvdScr,
            Source::Dvd,
            Source::DvdRip,
            Source::Hdtv,
            Source::Pdtv,
            Source::Sdtv,
            Source::WebDl,
            Source::WebRip,
            Source::BluRay,
            Source::BluRayRemux,
            Source::BrRip,
            Source::BdRip,
        ] {
            assert_eq!(s.as_str(), s.to_string());
        }
    }
}
