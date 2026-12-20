use core::fmt;
use core::fmt::Write as _;
use core::str::FromStr;

use crate::identifiers::{MbId, TmdbId, TvdbId};

const TMDB_PREFIX: &str = "tmdb:";
const TVDB_PREFIX: &str = "tvdb:";
const MBID_PREFIX: &str = "mbid:";
const MBID_SEPARATOR: char = ':';

/// Which provider entity a scored candidate resolves to — the per-media add key
/// an adoption upserts on.
///
/// # Wire format
/// `tmdb:<n>`, `tvdb:<n>` or `mbid:<artist>:<release group>`, each id written
/// as its type displays it; parsing accepts exactly that spelling.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(into = "String", try_from = "String")
)]
pub enum CandidateRef {
    Movie(TmdbId),
    Series(TvdbId),
    Music(MusicRef),
}

impl CandidateRef {
    fn parse(spelled: &str) -> Option<Self> {
        spelled
            .strip_prefix(TMDB_PREFIX)
            .and_then(canonical_number)
            .and_then(|id| TmdbId::try_from(id).ok())
            .map(Self::Movie)
            .or_else(|| {
                spelled
                    .strip_prefix(TVDB_PREFIX)
                    .and_then(canonical_number)
                    .and_then(|id| TvdbId::try_from(id).ok())
                    .map(Self::Series)
            })
            .or_else(|| {
                spelled
                    .strip_prefix(MBID_PREFIX)
                    .and_then(|ids| ids.split_once(MBID_SEPARATOR))
                    .and_then(|(artist, release_group)| {
                        MbId::try_from(artist)
                            .ok()
                            .zip(MbId::try_from(release_group).ok())
                    })
                    .map(|(artist, release_group)| MusicRef {
                        artist,
                        release_group,
                    })
                    .map(Self::Music)
            })
    }
}

impl fmt::Display for CandidateRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Movie(tmdb_id) => f.write_str(TMDB_PREFIX).and_then(|()| tmdb_id.fmt(f)),
            Self::Series(tvdb_id) => f.write_str(TVDB_PREFIX).and_then(|()| tvdb_id.fmt(f)),
            Self::Music(MusicRef {
                artist,
                release_group,
            }) => f
                .write_str(MBID_PREFIX)
                .and_then(|()| artist.fmt(f))
                .and_then(|()| f.write_char(MBID_SEPARATOR))
                .and_then(|()| release_group.fmt(f)),
        }
    }
}

impl FromStr for CandidateRef {
    type Err = CandidateRefError;

    fn from_str(spelled: &str) -> Result<Self, Self::Err> {
        Self::parse(spelled).ok_or_else(|| CandidateRefError(spelled.to_owned()))
    }
}

impl TryFrom<String> for CandidateRef {
    type Error = CandidateRefError;

    fn try_from(spelled: String) -> Result<Self, Self::Error> {
        spelled.parse()
    }
}

impl From<TmdbId> for CandidateRef {
    fn from(tmdb_id: TmdbId) -> Self {
        Self::Movie(tmdb_id)
    }
}

impl From<TvdbId> for CandidateRef {
    fn from(tvdb_id: TvdbId) -> Self {
        Self::Series(tvdb_id)
    }
}

impl From<MusicRef> for CandidateRef {
    fn from(music: MusicRef) -> Self {
        Self::Music(music)
    }
}

impl From<CandidateRef> for String {
    fn from(candidate: CandidateRef) -> Self {
        candidate.to_string()
    }
}

/// A MusicBrainz release group under its credited artist.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MusicRef {
    /// The credited artist (the add key).
    pub artist: MbId,
    pub release_group: MbId,
}

/// A candidate id that is not in the wire format.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a candidate id")]
pub struct CandidateRefError(String);

// Only the spelling `Display` writes: no sign, no leading zero.
fn canonical_number(digits: &str) -> Option<u32> {
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(digits)
        .filter(|digits| !digits.starts_with('0'))
        .and_then(|digits| digits.parse().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use proptest::prelude::*;

    use super::{CandidateRef, MusicRef};
    use crate::identifiers::{MbId, TmdbId, TvdbId};

    const ARTIST: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
    const MBID_PATTERN: &str = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

    proptest! {
        #[test]
        fn every_candidate_reads_back_what_it_writes(candidate in any_candidate()) {
            prop_assert_eq!(Ok(candidate.clone()), candidate.to_string().parse::<CandidateRef>());
        }
    }

    #[cfg(feature = "serde")]
    proptest! {
        #[test]
        fn every_candidate_serialises_as_its_wire_spelling(candidate in any_candidate()) {
            let json = serde_json::to_string(&candidate).expect("serialises");
            let read: CandidateRef = serde_json::from_str(&json).expect("deserialises");
            prop_assert_eq!((format!("\"{candidate}\""), candidate), (json, read));
        }
    }

    fn any_candidate() -> impl Strategy<Value = CandidateRef> {
        prop_oneof![
            (1..=u32::MAX).prop_map(|id| {
                CandidateRef::Movie(TmdbId::try_from(id).expect("a positive tmdb id"))
            }),
            (1..=u32::MAX).prop_map(|id| {
                CandidateRef::Series(TvdbId::try_from(id).expect("a positive tvdb id"))
            }),
            (MBID_PATTERN, MBID_PATTERN).prop_map(|(artist, release_group)| {
                CandidateRef::Music(MusicRef {
                    artist: MbId::try_from(artist).expect("a canonical artist mbid"),
                    release_group: MbId::try_from(release_group)
                        .expect("a canonical release group mbid"),
                })
            }),
        ]
    }
    const RELEASE_GROUP: &str = "0c1d2e3f-4a5b-4c6d-8e7f-901234567890";

    fn music() -> CandidateRef {
        CandidateRef::Music(MusicRef {
            artist: MbId::try_from(ARTIST).expect("canonical artist mbid"),
            release_group: MbId::try_from(RELEASE_GROUP).expect("canonical release group mbid"),
        })
    }

    #[test]
    fn each_media_reads_back_what_it_writes() {
        let candidates = [
            CandidateRef::Movie(TmdbId::try_from(603_u32).expect("a tmdb id")),
            CandidateRef::Series(TvdbId::try_from(81_189_u32).expect("a tvdb id")),
            music(),
        ];
        let spelled: Vec<String> = candidates.iter().map(ToString::to_string).collect();
        assert_eq!(
            vec![
                "tmdb:603".to_owned(),
                "tvdb:81189".to_owned(),
                format!("mbid:{ARTIST}:{RELEASE_GROUP}"),
            ],
            spelled,
            "each media writes its own prefix and ids"
        );
        let read: Vec<CandidateRef> = spelled
            .iter()
            .map(|id| id.parse().expect("a written id reads back"))
            .collect();
        assert_eq!(candidates.to_vec(), read, "every spelling round-trips");
    }

    #[test]
    fn a_spelling_display_never_writes_is_refused() {
        let one_part = format!("mbid:{ARTIST}");
        let upper_case = format!("mbid:{}:{RELEASE_GROUP}", ARTIST.to_uppercase());
        let three_parts = format!("mbid:{ARTIST}:{RELEASE_GROUP}:{RELEASE_GROUP}");
        let parsed: Vec<&str> = [
            "tmdb:0",
            "tmdb:x",
            "tmdb:007",
            "tmdb:+7",
            "tmdb:",
            "tvdb:-1",
            "imdb:1",
            "nonsense",
            &one_part,
            "mbid:a:b",
            &upper_case,
            &three_parts,
        ]
        .into_iter()
        .filter(|id| id.parse::<CandidateRef>().is_ok())
        .collect();
        assert!(
            parsed.is_empty(),
            "only a written spelling parses: {parsed:?}"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_carries_the_wire_spelling() {
        let json = serde_json::to_string(&music()).expect("serialises");
        assert_eq!(format!("\"mbid:{ARTIST}:{RELEASE_GROUP}\""), json);
        let read: CandidateRef = serde_json::from_str(&json).expect("deserialises");
        assert_eq!(music(), read, "the JSON string reads back");
        assert!(
            serde_json::from_str::<CandidateRef>("\"tmdb:0\"").is_err(),
            "a malformed id fails to deserialise"
        );
    }
}
