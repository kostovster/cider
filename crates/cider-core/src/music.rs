//! Music library domain — the persisted records cider tracks for the music
//! library.
//!
//! Fields are public per the DTO exception to *Encapsulate struct data* —
//! these records carry no invariant beyond what their construction site and
//! the schema's foreign keys enforce.

use core::fmt;

use jiff::Timestamp;

use crate::{MbId, QualityTier};

/// The MusicBrainz "Various Artists" special-purpose artist mbid.
pub const VARIOUS_ARTISTS_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// An artist tracked in the music library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Artist {
    /// Surrogate primary key.
    pub id: i64,
    /// MusicBrainz identifier — the natural key, unique across the library.
    pub mb_id: Option<MbId>,
    /// Display name.
    pub name: String,
    /// Name used for sorting (e.g. "Beatles, The").
    pub sort_name: String,
    /// ISO 3166-1 alpha-2 country code, when the metadata provider knows one.
    pub country: Option<String>,
    /// Genres the metadata provider tags the artist with, provider order.
    pub genres: Vec<String>,
    /// Whether the search loop includes this artist.
    pub monitored: bool,
    /// Metadata profile deciding which release types are tracked.
    pub metadata_profile_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the artist's files live under.
    pub root_folder_id: i64,
    /// Absolute path of the artist's library folder, when laid down.
    pub path: Option<String>,
    /// When the artist was added to the library.
    pub added_at: Timestamp,
    /// Last time the search loop ran for this artist, when ever.
    pub last_search_at: Option<Timestamp>,
    /// A Wikimedia Commons image URL for the artist, when enrichment resolved
    /// one. Populated from the keyless Wikidata/Commons enrichment, not the
    /// add-time MusicBrainz record.
    pub image_url: Option<String>,
    /// The artist's biography (English Wikipedia lead paragraph), when
    /// enrichment resolved one.
    pub bio: Option<String>,
    /// The Wikipedia attribution URL for [`Self::bio`], present iff `bio` is.
    pub bio_source_url: Option<String>,
}

impl Artist {
    /// Whether the artist is MusicBrainz's Various Artists, whose albums are
    /// compilations; known by its mbid, never its name.
    #[must_use]
    pub fn is_various_artists(&self) -> bool {
        self.mb_id
            .as_ref()
            .is_some_and(|id| id.as_str() == VARIOUS_ARTISTS_MBID)
    }
}

/// An album (release) of an [`Artist`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Album {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning artist.
    pub artist_id: i64,
    /// MusicBrainz release-group identifier, unique across the library.
    pub mb_id: Option<MbId>,
    /// Display title.
    pub title: String,
    /// What kind of release this is.
    pub release_type: ReleaseType,
    /// Release date, when known.
    pub released_at: Option<Timestamp>,
    /// Whether the search loop includes this album.
    pub monitored: bool,
    /// Cover Art Archive release-group front-cover URL, derived from
    /// [`Self::mb_id`] (no network fetch); `None` until derived at album
    /// create or a rescan refresh.
    pub cover_art_url: Option<String>,
}

impl Album {
    /// Since when the album has been missing: the later of its release date and
    /// `artist_added_at`, the day its artist was added.
    #[must_use]
    pub fn missing_since(&self, artist_added_at: Timestamp) -> Timestamp {
        crate::search_cadence::missing_since(self.released_at, artist_added_at)
    }

    /// Whether the album is monitored and released by `now`; an album with no
    /// release date counts as released.
    #[must_use]
    pub fn is_out(&self, now: Timestamp) -> bool {
        self.monitored && self.released_at.is_none_or(|released| released <= now)
    }
}

/// Which release of its release group an [`Album`]'s tracklist came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumEdition {
    /// The release group's standard edition, as the provider picks it.
    Standard,
    /// The named release.
    Release(MbId),
}

/// A track of an [`Album`].
// `track_number` is the domain term (a track's number on its disc) and the
// persisted `tracks.track_number` column name; renaming it to satisfy the
// struct-field-names lint would diverge from the schema and the
// `(album_id, disc_number, track_number)` UNIQUE key.
// allow-reason: `track_number` matches the schema column + UNIQUE key (above).
#[allow(clippy::struct_field_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Track {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning album.
    pub album_id: i64,
    /// MusicBrainz recording identifier, when linked.
    pub mb_id: Option<MbId>,
    /// Disc number within the album (`1` for single-disc releases).
    pub disc_number: u16,
    /// Track number within its disc. Unique with `(album_id, disc_number)`.
    pub track_number: u16,
    pub title: String,
    /// Track length in milliseconds, when known.
    pub duration_ms: Option<i64>,
}

/// The standing of a [`Track`] that is not on its album's standard edition.
/// A track on the standard edition carries no mark.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `tracks.edition_extra` column; [`Self::parse`] returns [`None`] for an
/// unrecognised string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EditionExtra {
    /// Not wanted: the track never makes its album missing and is never
    /// searched for. A file that lands on it is still kept.
    Optional,
    /// Wanted again because the operator asked for it; the track refresh never
    /// makes it optional again.
    Wanted,
}

const EDITION_EXTRA_OPTIONAL: &str = "optional";
const EDITION_EXTRA_WANTED: &str = "wanted";

impl EditionExtra {
    const ALL: [Self; 2] = [Self::Optional, Self::Wanted];

    /// The storage-contract string for this standing.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Optional => EDITION_EXTRA_OPTIONAL,
            Self::Wanted => EDITION_EXTRA_WANTED,
        }
    }

    /// Parse a stored `edition_extra` string. Returns [`None`] for an
    /// unrecognised string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|extra| extra.as_str() == value)
    }
}

/// An imported file backing a [`Track`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackFile {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning track.
    pub track_id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality tier the import resolved to, when classified.
    pub quality: Option<QualityTier>,
    /// Parsed-release metadata as a JSON document, when present.
    pub parsed: Option<String>,
    /// When the file was imported.
    pub imported_at: Timestamp,
    /// The grab whose download the file landed from, or `None` when none is
    /// known: a file no grab produced, or one recorded before files kept the
    /// link.
    pub grab_id: Option<i64>,
}

/// The kind of release an [`Album`] is. Closed enum — a new kind is a new
/// variant the compiler checks, never a free-form string.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `albums.release_type` column and the metadata-profile
/// `allowed_release_types` JSON array; the storage contract is frozen without a
/// migration. [`Self::parse`] returns [`None`] for an unrecognised string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReleaseType {
    /// A standard full-length album.
    Album,
    /// An extended play.
    Ep,
    Single,
    /// A compilation of previously released tracks.
    Compilation,
    /// A live recording.
    Live,
    /// A film / game soundtrack.
    Soundtrack,
    Other,
}

const RELEASE_ALBUM: &str = "Album";
const RELEASE_EP: &str = "Ep";
const RELEASE_SINGLE: &str = "Single";
const RELEASE_COMPILATION: &str = "Compilation";
const RELEASE_LIVE: &str = "Live";
const RELEASE_SOUNDTRACK: &str = "Soundtrack";
const RELEASE_OTHER: &str = "Other";

impl ReleaseType {
    /// Every release type, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::Album,
        Self::Ep,
        Self::Single,
        Self::Compilation,
        Self::Live,
        Self::Soundtrack,
        Self::Other,
    ];

    /// The storage-contract string for this release type.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Album => RELEASE_ALBUM,
            Self::Ep => RELEASE_EP,
            Self::Single => RELEASE_SINGLE,
            Self::Compilation => RELEASE_COMPILATION,
            Self::Live => RELEASE_LIVE,
            Self::Soundtrack => RELEASE_SOUNDTRACK,
            Self::Other => RELEASE_OTHER,
        }
    }

    /// Parse a storage `release_type` string. Returns [`None`] for an
    /// unrecognised string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|release_type| release_type.as_str() == value)
    }
}

impl fmt::Display for ReleaseType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What happened in a [`TrackHistory`] row. Closed enum — a new event is a new
/// variant the compiler checks, never a free-form string.
///
/// Each [`Self::as_str`] is the exact string persisted in the
/// `track_history.kind` column; the storage contract is frozen without a
/// migration. [`Self::parse`] returns [`None`] for an unrecognised string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TrackHistoryKind {
    /// A release was sent to the download client.
    Grabbed,
    /// A downloaded release was imported into the library.
    Imported,
    /// A better-quality release replaced an existing file.
    Upgraded,
    /// An import or grab failed (includes import conflicts).
    Failed,
    /// The track's file was removed from the library.
    Deleted,
}

const EVENT_GRABBED: &str = "grabbed";
const EVENT_IMPORTED: &str = "imported";
const EVENT_UPGRADED: &str = "upgraded";
const EVENT_FAILED: &str = "failed";
const EVENT_DELETED: &str = "deleted";

impl TrackHistoryKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Grabbed,
        Self::Imported,
        Self::Upgraded,
        Self::Failed,
        Self::Deleted,
    ];

    /// The storage-contract string for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => EVENT_GRABBED,
            Self::Imported => EVENT_IMPORTED,
            Self::Upgraded => EVENT_UPGRADED,
            Self::Failed => EVENT_FAILED,
            Self::Deleted => EVENT_DELETED,
        }
    }

    /// Parse a storage `kind` string. Returns [`None`] for an unrecognised
    /// string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            EVENT_GRABBED => Some(Self::Grabbed),
            EVENT_IMPORTED => Some(Self::Imported),
            EVENT_UPGRADED => Some(Self::Upgraded),
            EVENT_FAILED => Some(Self::Failed),
            EVENT_DELETED => Some(Self::Deleted),
            _ => None,
        }
    }
}

impl fmt::Display for TrackHistoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of a track's audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackHistory {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning track.
    pub track_id: i64,
    /// What happened.
    pub kind: TrackHistoryKind,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// The Cover Art Archive front-cover thumbnail URL for a release group.
///
/// A pure derivation of `mb_id` — no network fetch. Returns the canonical
/// `front-500` variant; when the archive holds no cover the URL 404s and
/// callers fall back to a placeholder rather than treating it as an error.
#[must_use]
pub fn release_group_cover_art_url(mb_id: &MbId) -> String {
    format!(
        "https://coverartarchive.org/release-group/{}/front-500",
        mb_id.as_str()
    )
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::Timestamp;

    use crate::{
        Album, Artist, EditionExtra, MbId, ReleaseType, TrackHistoryKind, VARIOUS_ARTISTS_MBID,
    };

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).expect("fixed timestamp is valid")
    }

    fn named_various_artists(mb_id: Option<&str>) -> Artist {
        Artist {
            id: 1,
            mb_id: mb_id.map(|id| MbId::try_from(id).expect("a canonical mbid")),
            name: "Various Artists".to_owned(),
            sort_name: "Various Artists".to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: at(1),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    #[test]
    fn various_artists_is_known_by_its_musicbrainz_id() {
        assert_eq!(
            [true, false, false],
            [
                named_various_artists(Some(VARIOUS_ARTISTS_MBID)).is_various_artists(),
                named_various_artists(Some("11111111-1111-4111-8111-111111111111"))
                    .is_various_artists(),
                named_various_artists(None).is_various_artists(),
            ],
            "the special mbid marks a compilation; an artist named Various Artists with \
             another mbid or none is not one",
        );
    }

    #[test]
    fn an_album_is_missing_from_the_later_of_its_release_and_its_artists_add() {
        let album = |released_at: Option<i64>| Album {
            id: 1,
            artist_id: 1,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: released_at.map(at),
            monitored: true,
            cover_art_url: None,
        };
        assert_eq!(
            [at(500), at(900), at(900)],
            [
                album(Some(500)).missing_since(at(100)),
                album(Some(500)).missing_since(at(900)),
                album(None).missing_since(at(900)),
            ],
        );
    }

    #[test]
    fn an_album_is_out_once_monitored_and_released() {
        let album = |released_at: Option<i64>, monitored: bool| Album {
            id: 1,
            artist_id: 1,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: released_at.map(at),
            monitored,
            cover_art_url: None,
        };
        assert_eq!(
            [true, false, false, true],
            [
                album(Some(500), true).is_out(at(500)),
                album(Some(501), true).is_out(at(500)),
                album(Some(500), false).is_out(at(500)),
                album(None, true).is_out(at(500)),
            ],
            "out on its release second, not a second before it, never unmonitored, and \
             always with no release date",
        );
    }

    #[test]
    fn edition_extra_round_trips_through_its_storage_string() {
        assert_eq!(
            (
                vec![Some(EditionExtra::Optional), Some(EditionExtra::Wanted)],
                None,
            ),
            (
                [EditionExtra::Optional, EditionExtra::Wanted]
                    .into_iter()
                    .map(|extra| EditionExtra::parse(extra.as_str()))
                    .collect::<Vec<_>>(),
                EditionExtra::parse("Optional"),
            ),
            "each standing parses back from its own string, and the parse is exact",
        );
    }

    #[test]
    fn history_kind_round_trips_through_storage_string() {
        for kind in TrackHistoryKind::ALL {
            assert_eq!(Some(kind), TrackHistoryKind::parse(kind.as_str()));
        }
    }

    #[test]
    fn unknown_history_kind_string_does_not_parse() {
        assert_eq!(None, TrackHistoryKind::parse("renamed"));
        assert_eq!(None, TrackHistoryKind::parse(""));
    }

    #[test]
    fn history_kind_display_matches_storage_string() {
        // Mirrors the movie/episode history kinds: grabbed/imported/upgraded/
        // failed/deleted, lowercase storage-contract strings.
        assert_eq!("grabbed", TrackHistoryKind::Grabbed.to_string());
        assert_eq!("imported", TrackHistoryKind::Imported.to_string());
        assert_eq!("upgraded", TrackHistoryKind::Upgraded.to_string());
        assert_eq!("failed", TrackHistoryKind::Failed.to_string());
        assert_eq!("deleted", TrackHistoryKind::Deleted.to_string());
    }

    #[test]
    fn release_type_all_lists_every_variant() {
        // ALL must enumerate the seven release types exactly once.
        assert_eq!(7, ReleaseType::ALL.len());
        assert!(ReleaseType::ALL.contains(&ReleaseType::Album));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Ep));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Single));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Compilation));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Live));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Soundtrack));
        assert!(ReleaseType::ALL.contains(&ReleaseType::Other));
    }

    #[test]
    fn every_release_type_parses_back_from_its_storage_string() {
        assert_eq!(
            ReleaseType::ALL.map(Some),
            ReleaseType::ALL.map(|release_type| ReleaseType::parse(release_type.as_str())),
            "each release type parses back from the string it stores",
        );
    }

    #[test]
    fn a_string_naming_no_release_type_parses_to_none() {
        assert_eq!(
            [None, None, None],
            ["album", "EP", ""].map(ReleaseType::parse),
            "only a release type's exact storage string parses",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn release_type_serializes_to_its_exact_storage_discriminant() {
        // The `albums.release_type` column and the metadata-profile
        // `allowed_release_types` JSON store these exact bare-name strings.
        // Frozen storage contract.
        for (variant, json) in [
            (ReleaseType::Album, "\"Album\""),
            (ReleaseType::Ep, "\"Ep\""),
            (ReleaseType::Single, "\"Single\""),
            (ReleaseType::Compilation, "\"Compilation\""),
            (ReleaseType::Live, "\"Live\""),
            (ReleaseType::Soundtrack, "\"Soundtrack\""),
            (ReleaseType::Other, "\"Other\""),
        ] {
            assert_eq!(
                json,
                serde_json::to_string(&variant).expect("serialize release type"),
                "the {variant:?} storage discriminant is frozen",
            );
            let back: ReleaseType = serde_json::from_str(json).expect("deserialize release type");
            assert_eq!(variant, back);
        }
    }

    #[test]
    fn cover_art_url_is_the_front_500_release_group_variant() {
        use crate::{MbId, release_group_cover_art_url};
        let mb_id = MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid");
        assert_eq!(
            release_group_cover_art_url(&mb_id),
            "https://coverartarchive.org/release-group/\
             f22942a1-6f70-4f48-866e-238cb2308fbd/front-500"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn artist_serde_round_trips() {
        use crate::{Artist, MbId};
        let artist = Artist {
            id: 1,
            mb_id: Some(MbId::try_from("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").expect("mbid")),
            name: "Radiohead".to_owned(),
            sort_name: "Radiohead".to_owned(),
            country: Some("GB".to_owned()),
            genres: vec!["Alternative".to_owned(), "Art rock".to_owned()],
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: Some("/data/music/Radiohead".to_owned()),
            added_at: Timestamp::from_second(2_000).expect("ts"),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        };
        let json = serde_json::to_string(&artist).expect("serialize artist");
        let back: Artist = serde_json::from_str(&json).expect("deserialize artist");
        assert_eq!(artist, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn album_carries_release_type_and_round_trips() {
        use crate::{Album, MbId, ReleaseType};
        let album = Album {
            id: 1,
            artist_id: 1,
            mb_id: Some(MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid")),
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(Timestamp::from_second(1_000).expect("ts")),
            monitored: true,
            cover_art_url: None,
        };
        let json = serde_json::to_string(&album).expect("serialize album");
        let back: Album = serde_json::from_str(&json).expect("deserialize album");
        assert_eq!(album, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn track_round_trips_with_optional_duration() {
        use crate::Track;
        let track = Track {
            id: 1,
            album_id: 1,
            mb_id: None,
            disc_number: 1,
            track_number: 5,
            title: "Karma Police".to_owned(),
            duration_ms: Some(261_000),
        };
        let json = serde_json::to_string(&track).expect("serialize track");
        let back: Track = serde_json::from_str(&json).expect("deserialize track");
        assert_eq!(track, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn track_file_round_trips() {
        use crate::{QualityTier, TrackFile};
        let file = TrackFile {
            id: 1,
            track_id: 1,
            path: "/data/music/Radiohead/OK Computer/05 Karma Police.flac".to_owned(),
            size_bytes: 41_000_000,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: Timestamp::from_second(3_000).expect("ts"),
            grab_id: Some(7),
        };
        let json = serde_json::to_string(&file).expect("serialize track file");
        let back: TrackFile = serde_json::from_str(&json).expect("deserialize track file");
        assert_eq!(file, back);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn track_history_round_trips() {
        use crate::{TrackHistory, TrackHistoryKind};
        let history = TrackHistory {
            id: 1,
            track_id: 1,
            kind: TrackHistoryKind::Imported,
            release_title: Some("OK Computer (1997) [FLAC]".to_owned()),
            created_at: Timestamp::from_second(4_000).expect("ts"),
        };
        let json = serde_json::to_string(&history).expect("serialize track history");
        let back: TrackHistory = serde_json::from_str(&json).expect("deserialize track history");
        assert_eq!(history, back);
    }
}
