//! Media-type discriminator — which library a root folder or quality profile
//! belongs to.
//!
//! Each [`MediaType::as_str`] is the exact string persisted in the
//! `root_folders.media_type` / `quality_profiles.media_type` columns. These
//! strings are the storage contract and must not drift without a migration;
//! [`MediaType::parse`] returns [`None`] for an unrecognised string so the
//! storage layer surfaces a clean error rather than panicking on bad data.

use core::fmt;

/// The kind of media a library section holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MediaType {
    Movies,
    /// TV series.
    Tv,
    Music,
}

const MEDIA_MOVIES: &str = "movies";
const MEDIA_TV: &str = "tv";
const MEDIA_MUSIC: &str = "music";

impl MediaType {
    /// Every media type, in declaration order.
    pub const ALL: [Self; 3] = [Self::Movies, Self::Tv, Self::Music];

    /// The storage-contract string for this media type.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movies => MEDIA_MOVIES,
            Self::Tv => MEDIA_TV,
            Self::Music => MEDIA_MUSIC,
        }
    }

    /// Parse a storage `media_type` string back into a [`MediaType`]. Returns
    /// [`None`] for an unrecognised string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|media| media.as_str() == value)
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod test {
    use super::MediaType;

    #[test]
    fn round_trips_through_storage_string() {
        for media in MediaType::ALL {
            assert_eq!(Some(media), MediaType::parse(media.as_str()));
        }
    }

    #[test]
    fn unknown_string_does_not_parse() {
        assert_eq!(None, MediaType::parse("books"));
        assert_eq!(None, MediaType::parse(""));
    }

    #[test]
    fn display_matches_storage_string() {
        assert_eq!("movies", MediaType::Movies.to_string());
        assert_eq!("tv", MediaType::Tv.to_string());
        assert_eq!("music", MediaType::Music.to_string());
    }
}
