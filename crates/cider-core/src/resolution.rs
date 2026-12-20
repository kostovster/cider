//! Video pixel-resolution dimension.

use core::fmt;

/// Scene-naming pixel resolution. Captures the vertical-line count only;
/// aspect ratio and exact pixel dimensions are not encoded.
///
/// Ordering is low-to-high so `BTreeSet` / `<` comparisons make sense:
/// `R480p < R720p < R1080p < R2160p`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Resolution {
    /// 480p (NTSC SD baseline).
    R480p,
    /// 576p (PAL SD baseline).
    R576p,
    /// 720p HD.
    R720p,
    /// 1080p Full HD.
    R1080p,
    /// 2160p (4K UHD).
    R2160p,
}

impl Resolution {
    const STR_480P: &'static str = "480p";
    const STR_576P: &'static str = "576p";
    const STR_720P: &'static str = "720p";
    const STR_1080P: &'static str = "1080p";
    const STR_2160P: &'static str = "2160p";

    /// Canonical scene-form string for this resolution.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::R480p => Self::STR_480P,
            Self::R576p => Self::STR_576P,
            Self::R720p => Self::STR_720P,
            Self::R1080p => Self::STR_1080P,
            Self::R2160p => Self::STR_2160P,
        }
    }
}

impl fmt::Display for Resolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod test {
    use super::Resolution;

    #[test]
    fn display_canonical_form() {
        assert_eq!("480p", Resolution::R480p.to_string());
        assert_eq!("576p", Resolution::R576p.to_string());
        assert_eq!("720p", Resolution::R720p.to_string());
        assert_eq!("1080p", Resolution::R1080p.to_string());
        assert_eq!("2160p", Resolution::R2160p.to_string());
    }

    #[test]
    fn ordering_is_low_to_high() {
        assert!(Resolution::R480p < Resolution::R576p);
        assert!(Resolution::R576p < Resolution::R720p);
        assert!(Resolution::R720p < Resolution::R1080p);
        assert!(Resolution::R1080p < Resolution::R2160p);
    }

    #[test]
    fn as_str_matches_display() {
        for r in [
            Resolution::R480p,
            Resolution::R576p,
            Resolution::R720p,
            Resolution::R1080p,
            Resolution::R2160p,
        ] {
            assert_eq!(r.as_str(), r.to_string());
        }
    }
}
