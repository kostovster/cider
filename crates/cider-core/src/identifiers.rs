//! External media identifiers — TMDB, TVDB, IMDb, and MusicBrainz — as
//! validated newtypes.
//!
//! Each wraps its inner value and exposes construction only through `TryFrom`,
//! so an invalid id is unrepresentable.

use core::fmt;

/// Reason a media identifier failed validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// A [`TmdbId`] was given a non-positive value (TMDB ids start at 1).
    #[error("TMDB id must be a positive integer, got {0}")]
    TmdbOutOfRange(i64),
    /// A [`TvdbId`] was given a non-positive value (TVDB ids start at 1).
    #[error("TVDB id must be a positive integer, got {0}")]
    TvdbOutOfRange(i64),
    /// An [`ImdbId`] string did not match the required `tt\d+` shape.
    #[error("IMDb id must match `tt` followed by digits, got {0:?}")]
    MalformedImdb(String),
    /// An [`MbId`] string was not a canonical RFC-4122 lowercase UUID.
    #[error("MusicBrainz id must be a canonical lowercase UUID, got {0:?}")]
    MalformedMb(String),
}

/// A The Movie Database identifier.
///
/// TMDB ids are positive integers; zero and negatives are rejected at
/// construction. Stored as `u32` because the public TMDB id space fits well
/// within it and a SQLite `INTEGER` round-trips it without loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u32")
)]
pub struct TmdbId(u32);

impl TmdbId {
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<i64> for TmdbId {
    type Error = IdError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u32::try_from(value)
            .ok()
            .filter(|inner| *inner != 0)
            .map(Self)
            .ok_or(IdError::TmdbOutOfRange(value))
    }
}

impl TryFrom<u32> for TmdbId {
    type Error = IdError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        if value == 0 {
            return Err(IdError::TmdbOutOfRange(i64::from(value)));
        }
        Ok(Self(value))
    }
}

impl fmt::Display for TmdbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A TheTVDB identifier.
///
/// TVDB ids are positive integers; zero and negatives are rejected at
/// construction. Stored as `u32` for the same reasons as [`TmdbId`]: the
/// public TVDB id space fits well within it and a SQLite `INTEGER` round-trips
/// it without loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "u32")
)]
pub struct TvdbId(u32);

impl TvdbId {
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<i64> for TvdbId {
    type Error = IdError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u32::try_from(value)
            .ok()
            .filter(|inner| *inner != 0)
            .map(Self)
            .ok_or(IdError::TvdbOutOfRange(value))
    }
}

impl TryFrom<u32> for TvdbId {
    type Error = IdError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        if value == 0 {
            return Err(IdError::TvdbOutOfRange(i64::from(value)));
        }
        Ok(Self(value))
    }
}

impl fmt::Display for TvdbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

const IMDB_PREFIX: &str = "tt";
// The fewest digits IMDb writes a title number with (`tt0133093`).
const IMDB_MIN_DIGITS: usize = 7;
const IMDB_PAD_DIGIT: char = '0';
// IMDb numbers run to eight digits today; the headroom keeps a longer future number valid while an untrusted multi-megabyte digit run is refused rather than stored.
const IMDB_MAX_DIGITS: usize = 10;

/// An IMDb title identifier (`tt` followed by digits, e.g. `tt0111161`).
///
/// The stored value is the full canonical form including the `tt` prefix,
/// normalised so the prefix is always present and the rest is digits-only,
/// zero-padded to IMDb's seven digits: `tt133093` and `tt00133093` are stored
/// as `tt0133093`, so one title has one value and `==` is title identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String")
)]
pub struct ImdbId(String);

impl ImdbId {
    /// The canonical `tt\d+` string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The id an indexer attached to a release, or `None` when it names no
    /// title.
    ///
    /// Indexers write the id in two shapes: the `tt\d+` form and the bare
    /// number. The bare form gains the prefix, and then the padding like any id.
    /// An empty, malformed or overlong value is unset rather than an error, because
    /// the release it rides on is still a release; so is an all-zero number, the
    /// placeholder some indexers write for "no id".
    #[must_use]
    pub fn from_indexer(value: &str) -> Option<Self> {
        let value = value.trim();
        let candidate = if value.bytes().all(|b| b.is_ascii_digit()) {
            format!("{IMDB_PREFIX}{value}")
        } else {
            value.to_owned()
        };
        Self::try_from(candidate).ok().filter(|id| {
            !id.0
                .chars()
                .skip(IMDB_PREFIX.len())
                .all(|digit| digit == IMDB_PAD_DIGIT)
        })
    }
}

impl TryFrom<String> for ImdbId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let digits = value.strip_prefix(IMDB_PREFIX);
        match digits {
            Some(rest)
                if (1..=IMDB_MAX_DIGITS).contains(&rest.len())
                    && rest.bytes().all(|b| b.is_ascii_digit()) =>
            {
                let number = rest.trim_start_matches(IMDB_PAD_DIGIT);
                let padding = String::from(IMDB_PAD_DIGIT)
                    .repeat(IMDB_MIN_DIGITS.saturating_sub(number.len()));
                Ok(Self(format!("{IMDB_PREFIX}{padding}{number}")))
            }
            _ => Err(IdError::MalformedImdb(value)),
        }
    }
}

impl TryFrom<&str> for ImdbId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::try_from(value.to_owned())
    }
}

impl fmt::Display for ImdbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A MusicBrainz identifier (MBID) — a canonical RFC-4122 lowercase UUID
/// (`8-4-4-4-12` lowercase hex, e.g. `b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d`).
///
/// MusicBrainz keys every artist, release, and recording with an MBID, so the
/// music library uses one as the natural cross-reference. The stored value is
/// the full canonical string; validation pins the exact shape (length, hyphen
/// positions, lowercase hex) so a malformed id is unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "String")
)]
pub struct MbId(String);

// The byte length of a canonical UUID: 32 hex digits plus four hyphens.
const MBID_LEN: usize = 36;
// The 0-based byte positions of the four hyphens in `8-4-4-4-12`.
const MBID_HYPHENS: [usize; 4] = [8, 13, 18, 23];

impl MbId {
    /// The canonical lowercase-UUID string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn is_canonical(value: &str) -> bool {
        if value.len() != MBID_LEN {
            return false;
        }
        value.bytes().enumerate().all(|(idx, byte)| {
            if MBID_HYPHENS.contains(&idx) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
    }
}

impl TryFrom<String> for MbId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if Self::is_canonical(&value) {
            Ok(Self(value))
        } else {
            Err(IdError::MalformedMb(value))
        }
    }
}

impl TryFrom<&str> for MbId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::try_from(value.to_owned())
    }
}

impl fmt::Display for MbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{IMDB_MAX_DIGITS, IdError, ImdbId, MbId, TmdbId, TvdbId};

    #[test]
    fn tmdb_id_accepts_positive() {
        let id = TmdbId::try_from(550_i64).expect("550 is a valid tmdb id");
        assert_eq!(550, id.get());
    }

    #[test]
    fn tmdb_id_rejects_zero() {
        assert_eq!(Err(IdError::TmdbOutOfRange(0)), TmdbId::try_from(0_i64));
        assert_eq!(Err(IdError::TmdbOutOfRange(0)), TmdbId::try_from(0_u32));
    }

    #[test]
    fn tmdb_id_rejects_negative() {
        assert_eq!(Err(IdError::TmdbOutOfRange(-7)), TmdbId::try_from(-7_i64));
    }

    #[test]
    fn tmdb_id_rejects_overflow() {
        let too_big = i64::from(u32::MAX) + 1;
        assert_eq!(
            Err(IdError::TmdbOutOfRange(too_big)),
            TmdbId::try_from(too_big)
        );
    }

    #[test]
    fn tvdb_id_accepts_positive() {
        let id = TvdbId::try_from(81189_i64).expect("81189 is a valid tvdb id");
        assert_eq!(81189, id.get());
    }

    #[test]
    fn tvdb_id_rejects_zero() {
        assert_eq!(Err(IdError::TvdbOutOfRange(0)), TvdbId::try_from(0_i64));
        assert_eq!(Err(IdError::TvdbOutOfRange(0)), TvdbId::try_from(0_u32));
    }

    #[test]
    fn tvdb_id_rejects_negative() {
        assert_eq!(Err(IdError::TvdbOutOfRange(-7)), TvdbId::try_from(-7_i64));
    }

    #[test]
    fn tvdb_id_rejects_overflow() {
        let too_big = i64::from(u32::MAX) + 1;
        assert_eq!(
            Err(IdError::TvdbOutOfRange(too_big)),
            TvdbId::try_from(too_big)
        );
    }

    #[test]
    fn tvdb_id_display_is_numeric() {
        let id = TvdbId::try_from(81189_i64).expect("valid tvdb id");
        assert_eq!("81189", id.to_string());
    }

    #[test]
    fn imdb_id_accepts_canonical() {
        let id = ImdbId::try_from("tt0111161").expect("canonical imdb id is valid");
        assert_eq!("tt0111161", id.as_str());
    }

    #[test]
    fn imdb_id_rejects_missing_prefix() {
        assert_eq!(
            Err(IdError::MalformedImdb("0111161".to_owned())),
            ImdbId::try_from("0111161")
        );
    }

    #[test]
    fn imdb_id_rejects_prefix_only() {
        assert_eq!(
            Err(IdError::MalformedImdb("tt".to_owned())),
            ImdbId::try_from("tt")
        );
    }

    #[test]
    fn imdb_id_rejects_non_digit_tail() {
        assert_eq!(
            Err(IdError::MalformedImdb("tt01a161".to_owned())),
            ImdbId::try_from("tt01a161")
        );
    }

    #[test]
    fn imdb_id_rejects_empty() {
        assert_eq!(
            Err(IdError::MalformedImdb(String::new())),
            ImdbId::try_from(String::new())
        );
    }

    #[test]
    fn imdb_id_display_is_canonical_form() {
        let id = ImdbId::try_from("tt9999999").expect("valid imdb id");
        assert_eq!("tt9999999", id.to_string());
    }

    #[test]
    fn an_indexer_id_in_canonical_form_is_read() {
        assert_eq!(
            Some("tt33764258".to_owned()),
            from_indexer("tt33764258"),
            "a canonical id is read as written"
        );
        assert_eq!(
            Some("tt0133093".to_owned()),
            from_indexer(" tt0133093 "),
            "surrounding whitespace is trimmed off the id"
        );
    }

    #[test]
    fn a_digits_only_indexer_id_gains_the_prefix_and_the_padding() {
        // torznab's `imdb` attribute carries the number alone, and Jackett
        // writes it without the zero padding IMDb itself uses.
        assert_eq!(
            Some("tt0133093".to_owned()),
            from_indexer("133093"),
            "a bare number gains the tt prefix and the padding"
        );
    }

    #[test]
    fn an_empty_malformed_or_placeholder_indexer_id_is_unset() {
        // An indexer that has no id writes an empty string or a zero; neither
        // names a title, so neither may be compared against one.
        for value in [
            "",
            "  ",
            "tt",
            "tt12a4",
            "abc",
            "-1",
            "0",
            "0000000",
            "tt0000000",
        ] {
            assert_eq!(None, from_indexer(value), "{value:?}");
        }
    }

    #[test]
    fn the_same_title_is_one_id_whatever_its_zero_padding() {
        let padded = ImdbId::try_from("tt0133093").expect("valid imdb id");
        for written in ["tt133093", "tt00133093"] {
            let id = ImdbId::try_from(written).expect("valid imdb id");
            assert_eq!(padded, id, "{written} is stored as IMDb's seven digits");
        }
        let long = ImdbId::try_from("tt33764258").expect("valid imdb id");
        assert_eq!(
            "tt33764258",
            long.as_str(),
            "an eight-digit number needs no padding"
        );
    }

    #[test]
    fn an_overlong_number_is_refused() {
        let longest = format!("tt{}", "1".repeat(IMDB_MAX_DIGITS));
        assert!(
            ImdbId::try_from(longest.as_str()).is_ok(),
            "a number at the cap is an id"
        );
        let overlong = format!("tt{}", "1".repeat(IMDB_MAX_DIGITS + 1));
        assert_eq!(
            Err(IdError::MalformedImdb(overlong.clone())),
            ImdbId::try_from(overlong.as_str()),
            "a number past the cap is malformed"
        );
        assert_eq!(
            None,
            from_indexer(&"1".repeat(1 << 20)),
            "an untrusted megabyte of digits names no title"
        );
    }

    #[test]
    fn different_titles_are_told_apart() {
        let movie = ImdbId::try_from("tt33764258").expect("valid imdb id");
        let namesake = ImdbId::try_from("tt40188305").expect("valid imdb id");
        assert_ne!(movie, namesake, "two numbers are two titles");
        // Padding is stripped, not every zero: tt1330930 is another title.
        let bare = ImdbId::try_from("tt133093").expect("valid imdb id");
        let shifted = ImdbId::try_from("tt1330930").expect("valid imdb id");
        assert_ne!(
            bare, shifted,
            "a trailing zero is part of the number, not padding"
        );
    }

    // A canonical RFC-4122 MusicBrainz id: 8-4-4-4-12 lowercase hex with
    // the four hyphens at the fixed positions. MusicBrainz MBIDs are exactly
    // this shape, so the newtype pins it.
    const VALID_MBID: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";

    #[test]
    fn mb_id_accepts_canonical_uuid() {
        let id = MbId::try_from(VALID_MBID).expect("canonical mbid is valid");
        assert_eq!(VALID_MBID, id.as_str());
    }

    #[test]
    fn mb_id_accepts_canonical_uuid_from_string() {
        let id = MbId::try_from(VALID_MBID.to_owned()).expect("canonical mbid is valid");
        assert_eq!(VALID_MBID, id.as_str());
    }

    #[test]
    fn mb_id_rejects_too_short() {
        let short = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600";
        assert_eq!(
            Err(IdError::MalformedMb(short.to_owned())),
            MbId::try_from(short),
        );
    }

    #[test]
    fn mb_id_rejects_too_long() {
        let long = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600dd";
        assert_eq!(
            Err(IdError::MalformedMb(long.to_owned())),
            MbId::try_from(long),
        );
    }

    #[test]
    fn mb_id_rejects_non_hex_digit() {
        // `z` is not a hex digit; everything else is canonical.
        let non_hex = "z10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
        assert_eq!(
            Err(IdError::MalformedMb(non_hex.to_owned())),
            MbId::try_from(non_hex),
        );
    }

    #[test]
    fn mb_id_rejects_uppercase_hex() {
        // Canonical form is lowercase; the uppercase `B` must be rejected.
        let upper = "B10BBBFC-CF9E-42E0-BE17-E2C3E1D2600D";
        assert_eq!(
            Err(IdError::MalformedMb(upper.to_owned())),
            MbId::try_from(upper),
        );
    }

    #[test]
    fn mb_id_rejects_misplaced_hyphens() {
        // Right length, hyphens in the wrong group boundaries (4-4-4-4-12).
        let misplaced = "b10b-bbfc-cf9e-42e0be17-e2c3e1d2600d";
        assert_eq!(
            Err(IdError::MalformedMb(misplaced.to_owned())),
            MbId::try_from(misplaced),
        );
    }

    #[test]
    fn mb_id_rejects_empty() {
        assert_eq!(
            Err(IdError::MalformedMb(String::new())),
            MbId::try_from(String::new()),
        );
    }

    #[test]
    fn mb_id_display_round_trips() {
        let id = MbId::try_from(VALID_MBID).expect("valid mbid");
        assert_eq!(VALID_MBID, id.to_string());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn mb_id_serde_round_trips_as_the_bare_string() {
        let id = MbId::try_from(VALID_MBID).expect("valid mbid");
        let json = serde_json::to_string(&id).expect("serialize mbid");
        // A `String` newtype serialises transparently as the inner string.
        assert_eq!(format!("\"{VALID_MBID}\""), json);
        let back: MbId = serde_json::from_str(&json).expect("deserialize mbid");
        assert_eq!(id, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn an_imdb_id_read_from_json_is_checked_and_padded() {
        let read: ImdbId = serde_json::from_str("\"tt133093\"").expect("deserialize imdb id");
        assert_eq!(
            ImdbId::try_from("tt0133093").expect("valid imdb id"),
            read,
            "an id read from json is padded like any other"
        );
        assert!(
            serde_json::from_str::<ImdbId>("\"tt12a4\"").is_err(),
            "a malformed id read from json is refused"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn tmdb_id_serde_round_trips_as_the_bare_number() {
        let id = TmdbId::try_from(550_u32).expect("valid tmdb id");
        let json = serde_json::to_string(&id).expect("serialize tmdb id");
        assert_eq!("550", json);
        let back: TmdbId = serde_json::from_str(&json).expect("deserialize tmdb id");
        assert_eq!(id, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_zero_tmdb_id_read_from_json_is_refused() {
        let refused = serde_json::from_str::<TmdbId>("0").expect_err("a zero tmdb id is refused");
        assert!(
            refused
                .to_string()
                .contains("TMDB id must be a positive integer"),
            "a zero tmdb id is refused as a non-positive TMDB id, got: {refused}"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn tvdb_id_serde_round_trips_as_the_bare_number() {
        let id = TvdbId::try_from(81189_u32).expect("valid tvdb id");
        let json = serde_json::to_string(&id).expect("serialize tvdb id");
        assert_eq!("81189", json);
        let back: TvdbId = serde_json::from_str(&json).expect("deserialize tvdb id");
        assert_eq!(id, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_zero_tvdb_id_read_from_json_is_refused() {
        let refused = serde_json::from_str::<TvdbId>("0").expect_err("a zero tvdb id is refused");
        assert!(
            refused
                .to_string()
                .contains("TVDB id must be a positive integer"),
            "a zero tvdb id is refused as a non-positive TVDB id, got: {refused}"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn an_uppercase_mb_id_read_from_json_is_refused() {
        let upper = format!("\"{}\"", VALID_MBID.to_uppercase());
        let refused =
            serde_json::from_str::<MbId>(&upper).expect_err("an uppercase mbid is refused");
        assert!(
            refused
                .to_string()
                .contains("MusicBrainz id must be a canonical lowercase UUID"),
            "an uppercase mbid is refused as a non-canonical MusicBrainz id, got: {refused}"
        );
    }

    fn from_indexer(value: &str) -> Option<String> {
        ImdbId::from_indexer(value).map(|id| id.as_str().to_owned())
    }
}
