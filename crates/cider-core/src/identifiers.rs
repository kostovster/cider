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
mod test;
