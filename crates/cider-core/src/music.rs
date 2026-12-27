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
    /// The first day it can have come out, at midnight UTC, when known.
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
mod test;
