//! Canonical indexer category enum and its Newznab numeric mapping.
//!
//! The variants map to the Newznab category numbering scheme operators
//! already know from Prowlarr / Sonarr / Radarr.

use std::collections::BTreeSet;

const CODE_MOVIES_HD: u16 = 2040;
const CODE_MOVIES_UHD: u16 = 2045;
const CODE_MOVIES_BLURAY: u16 = 2050;
const CODE_MOVIES_FOREIGN: u16 = 2010;
const CODE_TV_HD: u16 = 5040;
const CODE_TV_UHD: u16 = 5045;
const CODE_TV_ANIME: u16 = 5070;
const CODE_MUSIC_MP3: u16 = 3010;
const CODE_MUSIC_LOSSLESS: u16 = 3040;
// A parent code (`N000`) groups every `N0xx` child category, so `code / NEWZNAB_GROUP_SIZE` is the group ordinal.
const NEWZNAB_GROUP_SIZE: u16 = 1000;
const CODE_LIST_SEPARATOR: char = ',';

/// A canonical indexer category, identified by its Newznab numeric code.
///
/// `Other` carries the raw Newznab code for the long tail of categories
/// the orchestrator does not route on but a tracker may still report. It
/// keeps the mapping total without forcing an exhaustive variant list.
// allow-reason: `TVHD` / `TVUHD` are kept verbatim as operator-facing category vocabulary; camel-casing the all-caps acronyms would rename that vocabulary.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexerCategory {
    /// HD movies (Newznab 2040).
    MoviesHD,
    /// UHD / 2160p movies (Newznab 2045).
    MoviesUHD,
    /// Blu-ray movies (Newznab 2050).
    MoviesBluray,
    /// Foreign-language movies (Newznab 2010).
    MoviesForeign,
    /// HD TV (Newznab 5040).
    TVHD,
    /// UHD / 2160p TV (Newznab 5045).
    TVUHD,
    /// Anime TV (Newznab 5070).
    TVAnime,
    /// MP3 / lossy music (Newznab 3010).
    MusicMP3,
    /// Lossless music (Newznab 3040).
    MusicLossless,
    /// Any other Newznab code, carried verbatim.
    Other(u16),
}

impl IndexerCategory {
    /// The category a Newznab code token names, surrounding whitespace
    /// ignored, or `None` when the token is not a `u16` code.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        token.trim().parse::<u16>().ok().map(Self::from)
    }

    /// The Newznab numeric code for this category.
    #[must_use]
    pub const fn newznab_code(self) -> u16 {
        match self {
            Self::MoviesHD => CODE_MOVIES_HD,
            Self::MoviesUHD => CODE_MOVIES_UHD,
            Self::MoviesBluray => CODE_MOVIES_BLURAY,
            Self::MoviesForeign => CODE_MOVIES_FOREIGN,
            Self::TVHD => CODE_TV_HD,
            Self::TVUHD => CODE_TV_UHD,
            Self::TVAnime => CODE_TV_ANIME,
            Self::MusicMP3 => CODE_MUSIC_MP3,
            Self::MusicLossless => CODE_MUSIC_LOSSLESS,
            Self::Other(code) => code,
        }
    }

    /// Parse a comma-separated list of Newznab codes (the `cat` query
    /// parameter form) into a set of canonical categories. Tokens that
    /// are not valid `u16` codes are skipped.
    #[must_use]
    pub fn from_code_list(codes: &str) -> BTreeSet<Self> {
        codes
            .split(CODE_LIST_SEPARATOR)
            .filter_map(Self::parse)
            .collect()
    }

    /// Whether this category matches `other` for routing and query purposes,
    /// honouring Newznab parent/child grouping. A parent code (`N000`, e.g.
    /// `2000` Movies) covers every child in its thousand-block (`2040`, `2045`,
    /// …); equal codes match, and a parent matches any child of its block in
    /// either direction. Distinct children of the same parent do NOT match
    /// (`2040` HD vs `2045` UHD stay separate). Plain set-equality silently
    /// drops valid matches when a caller requests a parent code while an
    /// indexer advertises only children — which routes the search to zero
    /// indexers and returns nothing.
    #[must_use]
    pub const fn matches(self, other: Self) -> bool {
        let a = self.newznab_code();
        let b = other.newznab_code();
        a == b || Self::is_group_parent_of(a, b) || Self::is_group_parent_of(b, a)
    }

    const fn is_group_parent_of(parent: u16, child: u16) -> bool {
        parent != 0
            && parent.is_multiple_of(NEWZNAB_GROUP_SIZE)
            && child / NEWZNAB_GROUP_SIZE == parent / NEWZNAB_GROUP_SIZE
    }
}

impl From<u16> for IndexerCategory {
    fn from(code: u16) -> Self {
        match code {
            CODE_MOVIES_HD => Self::MoviesHD,
            CODE_MOVIES_UHD => Self::MoviesUHD,
            CODE_MOVIES_BLURAY => Self::MoviesBluray,
            CODE_MOVIES_FOREIGN => Self::MoviesForeign,
            CODE_TV_HD => Self::TVHD,
            CODE_TV_UHD => Self::TVUHD,
            CODE_TV_ANIME => Self::TVAnime,
            CODE_MUSIC_MP3 => Self::MusicMP3,
            CODE_MUSIC_LOSSLESS => Self::MusicLossless,
            other => Self::Other(other),
        }
    }
}

impl From<IndexerCategory> for u16 {
    fn from(category: IndexerCategory) -> Self {
        category.newznab_code()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::IndexerCategory;

    #[test]
    fn known_codes_round_trip_through_u16() {
        let known = [
            IndexerCategory::MoviesHD,
            IndexerCategory::MoviesUHD,
            IndexerCategory::MoviesBluray,
            IndexerCategory::MoviesForeign,
            IndexerCategory::TVHD,
            IndexerCategory::TVUHD,
            IndexerCategory::TVAnime,
            IndexerCategory::MusicMP3,
            IndexerCategory::MusicLossless,
        ];
        for category in known {
            let code: u16 = category.into();
            assert_eq!(category, IndexerCategory::from(code));
        }
    }

    #[test]
    fn unknown_code_maps_to_other_and_round_trips() {
        let category = IndexerCategory::from(9999);
        assert_eq!(IndexerCategory::Other(9999), category);
        let code: u16 = category.into();
        assert_eq!(9999, code);
    }

    #[test]
    fn known_numeric_codes_are_correct() {
        assert_eq!(2040, IndexerCategory::MoviesHD.newznab_code());
        assert_eq!(2010, IndexerCategory::MoviesForeign.newznab_code());
        assert_eq!(5070, IndexerCategory::TVAnime.newznab_code());
        assert_eq!(3040, IndexerCategory::MusicLossless.newznab_code());
    }

    #[test]
    fn a_code_token_parses_to_its_category_whatever_surrounds_it() {
        assert_eq!(
            [
                Some(IndexerCategory::MoviesHD),
                Some(IndexerCategory::TVHD),
                Some(IndexerCategory::Other(9000)),
            ],
            [
                IndexerCategory::parse("2040"),
                IndexerCategory::parse(" 5040 "),
                IndexerCategory::parse("9000"),
            ],
        );
    }

    #[test]
    fn a_token_that_is_not_a_u16_code_parses_to_none() {
        assert_eq!(
            [None, None, None],
            [
                IndexerCategory::parse(""),
                IndexerCategory::parse("x"),
                IndexerCategory::parse("70000"),
            ],
        );
    }

    #[test]
    fn from_code_list_parses_and_skips_garbage() {
        let parsed = IndexerCategory::from_code_list("2040, 5040 ,notanumber, 9000");
        assert!(parsed.contains(&IndexerCategory::MoviesHD));
        assert!(parsed.contains(&IndexerCategory::TVHD));
        assert!(parsed.contains(&IndexerCategory::Other(9000)));
        assert_eq!(3, parsed.len());
    }

    #[test]
    fn from_code_list_empty_yields_empty_set() {
        assert!(IndexerCategory::from_code_list("").is_empty());
    }

    #[test]
    fn parent_code_matches_children_in_its_block_both_directions() {
        let movies_parent = IndexerCategory::Other(2000);
        for child in [
            IndexerCategory::MoviesHD,
            IndexerCategory::MoviesUHD,
            IndexerCategory::MoviesBluray,
            IndexerCategory::MoviesForeign,
        ] {
            assert!(movies_parent.matches(child), "2000 should match {child:?}");
            assert!(child.matches(movies_parent), "{child:?} should match 2000");
        }
        assert!(IndexerCategory::Other(5000).matches(IndexerCategory::TVHD));
        assert!(IndexerCategory::Other(3000).matches(IndexerCategory::MusicLossless));
    }

    #[test]
    fn equal_codes_match_and_distinct_children_do_not() {
        assert!(IndexerCategory::MoviesHD.matches(IndexerCategory::MoviesHD));
        // 2040 (HD) and 2045 (UHD) are distinct children — must NOT match.
        assert!(!IndexerCategory::MoviesHD.matches(IndexerCategory::MoviesUHD));
    }

    #[test]
    fn different_groups_do_not_match() {
        assert!(!IndexerCategory::Other(2000).matches(IndexerCategory::TVHD));
        assert!(!IndexerCategory::MoviesHD.matches(IndexerCategory::TVHD));
        assert!(!IndexerCategory::Other(5000).matches(IndexerCategory::MoviesHD));
    }

    // The picker's codes must land on modelled variants, never `Other`, because an `Other` code degrades silently rather than erroring: TPB matches nothing and the Internet Archive drops its `mediatype:` clause.
    // Contract for `MEDIA_CATEGORIES` in `web/src/components/blocks/connection-editor-schema.ts`. The coupling is manual: nothing here fails if that table drifts.
    #[test]
    fn picker_media_codes_map_to_modelled_variants() {
        // Mirrors MEDIA_CATEGORIES verbatim.
        const PICKER_CHILDREN: [u16; 9] = [2010, 2040, 2045, 2050, 5040, 5045, 5070, 3010, 3040];

        for code in PICKER_CHILDREN {
            let category = IndexerCategory::from(code);
            assert!(
                !matches!(category, IndexerCategory::Other(_)),
                "picker code {code} must map to a modelled variant, not Other — an \
                 Other code degrades silently on the tracker adapters",
            );
            assert_eq!(
                code,
                category.newznab_code(),
                "picker code {code} must round-trip through the enum",
            );
        }

        // The parents are Other by construction, which is why the picker does
        // not write them at all.
        for parent in [2000_u16, 5000, 3000] {
            assert!(
                matches!(IndexerCategory::from(parent), IndexerCategory::Other(_)),
                "group parent {parent} is expected to be Other; if this changes, \
                 revisit whether the picker could write parents instead",
            );
        }
    }
}
