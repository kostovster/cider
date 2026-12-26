//! Music-metadata transfer types — the shape a music-metadata provider returns
//! to the orchestrator, independent of any one provider's wire format.
//!
//! These are **distinct** from the persisted music-library records
//! ([`crate::Artist`], [`crate::Album`], [`crate::Track`]): those carry storage
//! keys and library state (`monitored`, profile ids, paths); these carry only
//! what a provider knows about an upstream entity. The two never substitute for
//! each other.

use std::collections::HashSet;
use std::iter;

use crate::{MbId, ReleaseType};

/// A single artist search result — enough to disambiguate and pick, not the
/// full record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArtistMetadataSearchResult {
    /// MusicBrainz identifier of this artist.
    pub mb_id: MbId,
    /// Display name.
    pub name: String,
    /// Name used for sorting (e.g. "Beatles, The"), when the provider gives one.
    pub sort_name: Option<String>,
    /// Short disambiguation comment distinguishing same-named artists
    /// (e.g. "UK rock band"), when present.
    pub disambiguation: Option<String>,
    /// ISO 3166-1 alpha-2 country code, when the provider knows one.
    pub country: Option<String>,
}

/// A single album (release-group) search result — enough to disambiguate and
/// pick, not the full record.
///
/// Adding the album adds one of its credited artists. A row without a `credit`
/// is shown but cannot be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumMetadataSearchResult {
    /// MusicBrainz release-group identifier.
    pub mb_id: MbId,
    /// Display title.
    pub title: String,
    /// The release kind mapped from the MusicBrainz primary/secondary types.
    pub release_type: ReleaseType,
    /// First-release year, when the provider knows one.
    pub year: Option<u16>,
    /// The artist credit, when the row credits an artist with an identifier.
    pub credit: Option<AlbumCredit>,
}

/// One artist an album credits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditedArtist {
    /// MusicBrainz identifier of the artist.
    pub mb_id: MbId,
    /// The name the album credits the artist under.
    pub name: String,
}

/// An album's artist credit: the credit as written and the artists it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCredit {
    line: String,
    first: CreditedArtist,
    rest: Vec<CreditedArtist>,
}

impl AlbumCredit {
    /// The credit written `line` naming `artists` in credit order, or `None`
    /// when `artists` is empty.
    #[must_use]
    pub fn new(line: String, artists: Vec<CreditedArtist>) -> Option<Self> {
        let mut artists = artists.into_iter();
        artists.next().map(|first| Self {
            line,
            first,
            rest: artists.collect(),
        })
    }

    /// The credit as written, e.g. "Voltage & Shy FX feat. Agent Sasco".
    #[must_use]
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The credited artists, in credit order.
    pub fn artists(&self) -> impl Iterator<Item = &CreditedArtist> + use<'_> {
        iter::once(&self.first).chain(&self.rest)
    }

    #[must_use]
    pub const fn first(&self) -> &CreditedArtist {
        &self.first
    }
}

/// The full metadata record for a single artist, fetched after a candidate is
/// chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArtistMetadata {
    /// MusicBrainz identifier.
    pub mb_id: MbId,
    /// Display name.
    pub name: String,
    /// Name used for sorting, when the provider gives one.
    pub sort_name: Option<String>,
    /// Disambiguation comment, when present.
    pub disambiguation: Option<String>,
    /// ISO 3166-1 alpha-2 country code, when known.
    pub country: Option<String>,
    /// Genres the provider tags the artist with, provider order.
    pub genres: Vec<String>,
    /// Bare Wikidata QID (e.g. `Q11649`) parsed from the MusicBrainz `wikidata`
    /// url-rel, when present — the join key into the keyless image/bio
    /// enrichment. Absent when the artist has no Wikidata relation.
    pub wikidata_qid: Option<String>,
}

/// An album-level metadata record — one MusicBrainz release group.
///
/// Keyed on the release-group MBID (the stable album identity across its
/// individual releases).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AlbumMetadata {
    /// MusicBrainz release-group identifier.
    pub mb_id: MbId,
    /// Display title.
    pub title: String,
    /// The release kind mapped from the MusicBrainz primary/secondary types.
    pub release_type: ReleaseType,
    /// First-release year, parsed from a possibly partial MusicBrainz date
    /// (`YYYY`, `YYYY-MM`, or `YYYY-MM-DD`), when the provider knows one.
    pub year: Option<u16>,
}

/// A track-level metadata record — one track of a release.
///
/// Carries its own `disc_number` (from the enclosing medium) and its own
/// `artist_credit` (the joined per-track credit string), so a compilation or a
/// various-artists release keeps each track's true artist rather than
/// inheriting the release-group artist.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackMetadata {
    /// MusicBrainz recording identifier, when the provider links one.
    pub mb_id: Option<MbId>,
    /// Disc number within the release (`1` for single-disc releases). Comes
    /// from the position of the enclosing medium, not the track itself.
    pub disc_number: u16,
    /// Track number within its disc.
    pub track_number: u16,
    pub title: String,
    /// The joined per-track artist-credit display string (e.g.
    /// "Artist A feat. Artist B"). Independent of the release-group artist so a
    /// various-artists compilation keeps each track's real credit.
    pub artist_credit: String,
    /// Track length in milliseconds, when known.
    pub duration_ms: Option<i64>,
}

impl TrackMetadata {
    /// The track's artist credit without surrounding whitespace; `None` when the
    /// provider lists none.
    #[must_use]
    pub fn known_credit(&self) -> Option<&str> {
        Some(self.artist_credit.trim()).filter(|credit| !credit.is_empty())
    }

    /// `listed` in order, each disc-and-track slot at its first listing only.
    pub fn first_per_slot(listed: &[Self]) -> impl Iterator<Item = &Self> + use<'_> {
        let mut slots = HashSet::new();
        listed
            .iter()
            .filter(move |track| slots.insert((track.disc_number, track.track_number)))
    }
}

/// One edition (release) of a release group: its id and the track count of
/// each of its media, in disc order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionSummary {
    /// MusicBrainz release identifier.
    pub id: MbId,
    /// Tracks on each medium; the first is disc 1.
    pub media_track_counts: Vec<u32>,
}

impl EditionSummary {
    /// Whether the edition has a disc `disc` listing at least `track` tracks.
    #[must_use]
    pub fn has_slot(&self, disc: u16, track: u16) -> bool {
        usize::from(disc)
            .checked_sub(1)
            .and_then(|index| self.media_track_counts.get(index))
            .is_some_and(|&count| 0 < track && u32::from(track) <= count)
    }
}

/// The editions of a release group that list a track, best first: the standard
/// edition, then the others in the provider's ranking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editions {
    standard: EditionSummary,
    others: Vec<EditionSummary>,
}

impl Editions {
    /// `ranked`, best first; `None` when it is empty.
    #[must_use]
    pub fn new(ranked: Vec<EditionSummary>) -> Option<Self> {
        let mut ranked = ranked.into_iter();
        ranked.next().map(|standard| Self {
            standard,
            others: ranked.collect(),
        })
    }

    #[must_use]
    pub const fn standard(&self) -> &EditionSummary {
        &self.standard
    }

    /// The editions other than the standard one, best first.
    #[must_use]
    pub fn others(&self) -> &[EditionSummary] {
        &self.others
    }
}

#[cfg(test)]
mod test {
    use super::{
        AlbumCredit, ArtistMetadataSearchResult, CreditedArtist, EditionSummary, Editions,
        TrackMetadata,
    };
    use crate::MbId;

    fn edition(id: &str, media: &[u32]) -> EditionSummary {
        EditionSummary {
            id: MbId::try_from(id).expect("a valid mbid"),
            media_track_counts: media.to_vec(),
        }
    }

    #[test]
    fn an_edition_has_a_slot_only_on_a_disc_long_enough() {
        let collector = edition("24036e7c-ef22-40db-a688-d30f2b9f4b44", &[12, 6]);
        assert_eq!(
            [true, true, false, false, false, false],
            [(1, 12), (2, 6), (2, 7), (3, 1), (0, 1), (1, 0)]
                .map(|(disc, track)| collector.has_slot(disc, track)),
            "12 + 6 tracks: 1-12 and 2-6 are slots; 2-7, a third disc, disc 0 and track 0 are not",
        );
    }

    #[test]
    fn a_slot_listed_twice_keeps_its_first_listing() {
        let listed = |disc: u16, number: u16, title: &str| TrackMetadata {
            mb_id: None,
            disc_number: disc,
            track_number: number,
            title: title.to_owned(),
            artist_credit: "Kid Loco".to_owned(),
            duration_ms: None,
        };
        let tracks = [
            listed(1, 1, "Love Me Sweet"),
            listed(1, 2, "She Never Came Back"),
            listed(1, 1, "Love Me Sweet (Edit)"),
            listed(2, 1, "Bonus"),
        ];
        assert_eq!(
            vec!["Love Me Sweet", "She Never Came Back", "Bonus"],
            TrackMetadata::first_per_slot(&tracks)
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            "the second listing of 1-1 is dropped; 2-1 is another slot, kept in order",
        );
    }

    #[test]
    fn editions_rank_their_first_as_the_standard_edition() {
        let standard = edition("0f34c5c5-d445-4988-9ac6-5c4d9a3ca807", &[12]);
        let collector = edition("24036e7c-ef22-40db-a688-d30f2b9f4b44", &[12, 6]);
        let editions = Editions::new(vec![standard.clone(), collector.clone()])
            .expect("two editions are some");
        assert_eq!(
            (&standard, vec![collector], true),
            (
                editions.standard(),
                editions.others().to_vec(),
                Editions::new(Vec::new()).is_none(),
            ),
            "the first edition is the standard one, the rest follow; no edition is none",
        );
    }

    // `AlbumMetadata` / `ArtistMetadata` / `ReleaseType` and the release-group
    // mbid are exercised only by the serde round-trip tests below, so they are
    // gated on the same feature — without it the no-features `cargo test`
    // reports them as unused (`-D unused`).
    #[cfg(feature = "serde")]
    use super::{AlbumMetadata, ArtistMetadata};
    #[cfg(feature = "serde")]
    use crate::ReleaseType;

    const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    #[cfg(feature = "serde")]
    const RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
    const RECORDING_MBID: &str = "f970f1e0-0be9-4fa8-9f3d-6a8d9c3f8e2a";
    const VOLTAGE_MBID: &str = "cabad801-2306-46e0-a01d-dc1fd030f1d9";
    const SHY_FX_MBID: &str = "ee459bd7-9768-4cc2-9452-a09700c4aeaa";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("fixture mbid parses")
    }

    #[test]
    fn search_result_holds_its_fields() {
        let result = ArtistMetadataSearchResult {
            mb_id: mbid(ARTIST_MBID),
            name: "Radiohead".to_owned(),
            sort_name: Some("Radiohead".to_owned()),
            disambiguation: Some("UK rock band".to_owned()),
            country: Some("GB".to_owned()),
        };
        assert_eq!("Radiohead", result.name);
        assert_eq!(ARTIST_MBID, result.mb_id.as_str());
        assert_eq!(Some("GB".to_owned()), result.country);
    }

    #[test]
    fn an_album_credit_names_at_least_one_artist() {
        assert_eq!(
            None,
            AlbumCredit::new("Nobody".to_owned(), Vec::new()),
            "a credit naming no artist is not a credit",
        );
    }

    #[test]
    fn an_album_credit_keeps_its_artists_in_credit_order() {
        let voltage = CreditedArtist {
            mb_id: mbid(VOLTAGE_MBID),
            name: "Voltage".to_owned(),
        };
        let shy_fx = CreditedArtist {
            mb_id: mbid(SHY_FX_MBID),
            name: "Shy FX".to_owned(),
        };
        let credit = AlbumCredit::new(
            "Voltage & Shy FX".to_owned(),
            vec![voltage.clone(), shy_fx.clone()],
        )
        .expect("a credit naming two artists");
        assert_eq!("Voltage & Shy FX", credit.line(), "the credit as written");
        assert_eq!(&voltage, credit.first(), "the first credited artist");
        assert_eq!(
            vec![&voltage, &shy_fx],
            credit.artists().collect::<Vec<_>>(),
            "every credited artist, in credit order",
        );
    }

    #[test]
    fn track_metadata_carries_its_own_disc_and_credit() {
        let track = TrackMetadata {
            mb_id: Some(mbid(RECORDING_MBID)),
            disc_number: 2,
            track_number: 3,
            title: "Some Track".to_owned(),
            artist_credit: "Artist A feat. Artist B".to_owned(),
            duration_ms: Some(240_000),
        };
        assert_eq!(2, track.disc_number);
        assert_eq!("Artist A feat. Artist B", track.artist_credit);
    }

    #[test]
    fn a_blank_credit_is_no_known_credit() {
        let credited = |credit: &str| TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Some Track".to_owned(),
            artist_credit: credit.to_owned(),
            duration_ms: None,
        };
        assert_eq!(
            [Some("Artist A feat. Artist B".to_owned()), None, None],
            [" Artist A feat. Artist B ", "", " \t"]
                .map(|credit| credited(credit).known_credit().map(str::to_owned)),
            "a credit is read without the whitespace around it, and a blank one is none",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn artist_search_result_serde_round_trips() {
        let result = ArtistMetadataSearchResult {
            mb_id: mbid(ARTIST_MBID),
            name: "Radiohead".to_owned(),
            sort_name: None,
            disambiguation: None,
            country: None,
        };
        let json = serde_json::to_string(&result).expect("serialize");
        let back: ArtistMetadataSearchResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(result, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn artist_metadata_serde_round_trips() {
        let artist = ArtistMetadata {
            mb_id: mbid(ARTIST_MBID),
            name: "Radiohead".to_owned(),
            sort_name: Some("Radiohead".to_owned()),
            disambiguation: Some("UK rock band".to_owned()),
            country: Some("GB".to_owned()),
            genres: vec!["Alternative".to_owned(), "Art rock".to_owned()],
            wikidata_qid: Some("Q11649".to_owned()),
        };
        let json = serde_json::to_string(&artist).expect("serialize");
        let back: ArtistMetadata = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(artist, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn album_metadata_serde_round_trips_with_release_type() {
        let album = AlbumMetadata {
            mb_id: mbid(RG_MBID),
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            year: Some(1997),
        };
        let json = serde_json::to_string(&album).expect("serialize");
        let back: AlbumMetadata = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(album, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn track_metadata_serde_round_trips() {
        let track = TrackMetadata {
            mb_id: None,
            disc_number: 1,
            track_number: 5,
            title: "Karma Police".to_owned(),
            artist_credit: "Radiohead".to_owned(),
            duration_ms: Some(261_000),
        };
        let json = serde_json::to_string(&track).expect("serialize");
        let back: TrackMetadata = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(track, back);
    }
}
