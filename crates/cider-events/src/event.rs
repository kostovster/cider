//! The domain [`Event`] enum and its typed `data` payloads.
//!
//! Each variant maps to exactly one CloudEvents `type` string
//! (`cider.<domain>.<action>.v1`) and carries a typed payload
//! that becomes the envelope's `data` field. The payload structs here are where
//! each event's `data` shape is defined; the API's OpenAPI spec does not
//! include them.
//!
//! Date and URL fields are `value_type = String` for the schema
//! because cider-events does not enable utoipa's `jiff`/`url` integrations;
//! the runtime serialization is still RFC3339 / URL strings via serde.

use cider_core::{MediaType, QualityTier, TmdbId};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// CloudEvents `source` for every event cider emits.
pub const EVENT_SOURCE: &str = "cider";

/// `cider.media.grabbed.v1` — a release was sent to the download client.
pub const TYPE_MEDIA_GRABBED: &str = "cider.media.grabbed.v1";
/// `cider.media.imported.v1` — a file was moved into the library.
pub const TYPE_MEDIA_IMPORTED: &str = "cider.media.imported.v1";
/// `cider.media.upgraded.v1` — a library file was replaced with better quality.
pub const TYPE_MEDIA_UPGRADED: &str = "cider.media.upgraded.v1";
/// `cider.media.import_conflict.v1` — an import hit a non-overwritable
/// destination collision.
pub const TYPE_MEDIA_IMPORT_CONFLICT: &str = "cider.media.import_conflict.v1";
/// `cider.media.imported_partial.v1` — only some of an album's monitored tracks
/// landed.
///
/// A distinct type from the full import so the external album subscriber
/// (`enhance-album.sh`) can tell a complete album from a partial one without
/// inspecting the payload. Emitted instead of [`Event::AlbumImported`] when the
/// landed track set does not cover every monitored track of the album.
pub const TYPE_ALBUM_IMPORTED_PARTIAL: &str = "cider.media.imported_partial.v1";
/// `cider.indexer.failed.v1` — an indexer became unhealthy (operational).
pub const TYPE_INDEXER_FAILED: &str = "cider.indexer.failed.v1";
/// `cider.request.created.v1` — a user submitted a request.
pub const TYPE_REQUEST_CREATED: &str = "cider.request.created.v1";
/// `cider.request.approved.v1` — a request was approved.
pub const TYPE_REQUEST_APPROVED: &str = "cider.request.approved.v1";
/// `cider.request.declined.v1` — a request was declined.
pub const TYPE_REQUEST_DECLINED: &str = "cider.request.declined.v1";
/// `cider.request.completed.v1` — an approved request was fully satisfied by an
/// import.
pub const TYPE_REQUEST_COMPLETED: &str = "cider.request.completed.v1";
/// `cider.media.cleaned.v1` — a watched-media cleanup run completed.
///
/// Emitted once per cleanup firing, in report-only and execute mode alike, so
/// the run is auditable even when the movie rows it removed (and their cascaded
/// history) are gone. Carries the per-item actions, the skip count, and a
/// `reason` when the run stopped with nothing planned.
pub const TYPE_MEDIA_CLEANED: &str = "cider.media.cleaned.v1";

/// The imported / upgraded file's identity carried on media events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FilePayload {
    /// Absolute path of the file in the library.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality tier the file resolved to (e.g. `BluRay1080p`).
    #[schema(value_type = String)]
    pub quality: QualityTier,
}

/// `data` for [`Event::MediaGrabbed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaGrabbed {
    /// Library movie id.
    pub movie_id: i64,
    /// TMDB id of the movie.
    #[schema(value_type = u32)]
    pub tmdb_id: TmdbId,
    /// Movie title.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
    /// Display name of the grabbed release.
    pub release_name: String,
    /// Quality tier the grabbed release scored as.
    #[schema(value_type = String)]
    pub quality: QualityTier,
}

/// `data` for [`Event::MediaImported`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaImported {
    /// Library movie id.
    pub movie_id: i64,
    /// TMDB id of the movie.
    #[schema(value_type = u32)]
    pub tmdb_id: TmdbId,
    /// Movie title.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
    /// The file that landed in the library.
    pub file: FilePayload,
}

/// `data` for [`Event::MediaUpgraded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaUpgraded {
    /// Library movie id.
    pub movie_id: i64,
    /// TMDB id of the movie.
    #[schema(value_type = u32)]
    pub tmdb_id: TmdbId,
    /// Movie title.
    pub title: String,
    /// Release year, when known.
    pub year: Option<u16>,
    /// The new file that replaced the held ones.
    pub file: FilePayload,
    /// The best quality tier, by the profile's order, among the replaced files.
    #[schema(value_type = String)]
    pub previous_quality: QualityTier,
}

/// `data` for [`Event::MediaImportConflict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaImportConflict {
    /// Library movie id.
    pub movie_id: i64,
    /// TMDB id of the movie.
    #[schema(value_type = u32)]
    pub tmdb_id: TmdbId,
    /// Movie title.
    pub title: String,
    /// Source path of the release that could not be imported.
    pub source_path: String,
    /// Destination path that already exists with different content.
    pub destination_path: String,
}

/// The imported / upgraded episode file's identity carried on TV media events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeFilePayload {
    /// Absolute path of the file in the library.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality tier the file resolved to (e.g. `WebDl1080p`), when classified.
    #[schema(value_type = Option<String>)]
    pub quality: Option<QualityTier>,
}

impl EpisodeFilePayload {
    #[must_use]
    pub const fn new(path: String, size_bytes: u64, quality: Option<QualityTier>) -> Self {
        Self {
            path,
            size_bytes,
            quality,
        }
    }
}

/// `data` for [`Event::EpisodeGrabbed`].
///
/// Emitted once per grab, automatic or manual, that sends a release covering
/// library episodes to the download client. Mirrors the movie [`MediaGrabbed`]
/// payload but in the TV scope; `quality` is the release's resolved tier, or
/// `None` when the title parsed to no recognised tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeGrabbed {
    /// Library series id.
    pub series_id: i64,
    /// Series title.
    pub series_title: String,
    /// Season number the grabbed release belongs to (`0` for specials).
    pub season: u16,
    /// Episode numbers the grabbed release backs.
    pub episodes: Vec<u16>,
    /// Display name of the grabbed release.
    pub release_name: String,
    /// Quality tier the grabbed release scored as, when classified.
    #[schema(value_type = Option<String>)]
    pub quality: Option<QualityTier>,
}

/// `data` for [`Event::EpisodeImported`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeImported {
    /// Library series id.
    pub series_id: i64,
    /// Series title.
    pub series_title: String,
    /// Season number the file's episodes belong to (`0` for specials).
    pub season: u16,
    /// Episode numbers the file backs (one entry for a single episode, several
    /// for a multi-episode file).
    pub episodes: Vec<u16>,
    /// The file that landed in the library.
    pub file: EpisodeFilePayload,
}

/// `data` for [`Event::EpisodeUpgraded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeUpgraded {
    /// Library series id.
    pub series_id: i64,
    /// Series title.
    pub series_title: String,
    /// Season number the file's episodes belong to (`0` for specials).
    pub season: u16,
    /// Episode numbers the file backs.
    pub episodes: Vec<u16>,
    /// The new file that replaced the held ones.
    pub file: EpisodeFilePayload,
    /// The best quality tier among the replaced files, when it was classified.
    #[schema(value_type = Option<String>)]
    pub previous_quality: Option<QualityTier>,
}

/// `data` for [`Event::EpisodeImportConflict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeImportConflict {
    /// Library series id.
    pub series_id: i64,
    /// Series title.
    pub series_title: String,
    /// Season number the file's episodes belong to (`0` for specials).
    pub season: u16,
    /// Episode numbers the file would have backed.
    pub episodes: Vec<u16>,
    /// Source path of the release that could not be imported.
    pub source_path: String,
    /// Destination path that already exists with different content.
    pub destination_path: String,
}

/// One landed track inside an [`AlbumImported`] / [`AlbumImportedPartial`]
/// payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackPayload {
    /// Disc number within the album (`1` for a single-disc release).
    pub disc: u16,
    /// Track number within its disc.
    pub track: u16,
    /// Track title.
    pub title: String,
    /// Per-track artist, set only for a compilation; `None` for a
    /// single-artist album.
    pub artist: Option<String>,
    /// Absolute path of the imported file in the library.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Resolved quality tier, when classified; `null` for an unclassified
    /// audio file.
    #[schema(value_type = Option<String>)]
    pub quality: Option<QualityTier>,
}

impl TrackPayload {
    #[must_use]
    pub const fn new(
        disc: u16,
        track: u16,
        title: String,
        artist: Option<String>,
        path: String,
        size_bytes: u64,
        quality: Option<QualityTier>,
    ) -> Self {
        Self {
            disc,
            track,
            title,
            artist,
            path,
            size_bytes,
            quality,
        }
    }
}

/// `data` for [`Event::AlbumGrabbed`]: a release for the album was sent to the
/// download client. `quality` is the release's resolved tier, or `None` when
/// the title parsed to no recognised tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumGrabbed {
    /// Library album id.
    pub album_id: i64,
    /// Album title.
    pub album: String,
    /// Library artist id.
    pub artist_id: i64,
    /// Album artist (the V/A sentinel artist for a compilation).
    pub artist: String,
    /// MusicBrainz release-group id of the album, when linked (also the event
    /// `subject`).
    pub release_group_mbid: Option<String>,
    /// Display name of the grabbed release.
    pub release_name: String,
    /// Quality tier the grabbed release scored as, when classified.
    #[schema(value_type = Option<String>)]
    pub quality: Option<QualityTier>,
}

/// `data` for [`Event::AlbumImported`] — a complete album landed.
///
/// Emitted once per album, after the per-track file loop, when every monitored
/// track of the album holds a file after the import. `tracks` lists the files
/// the import landed, in disc/track order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumImported {
    /// Library album id.
    pub album_id: i64,
    /// Album title.
    pub album: String,
    /// Library artist id.
    pub artist_id: i64,
    /// Album artist (the V/A sentinel artist for a compilation).
    pub artist: String,
    /// MusicBrainz release-group id of the album, when linked — the album
    /// event's natural key (also the event `subject`).
    pub release_group_mbid: Option<String>,
    /// Whether the album is a compilation (filed under `Compilations/`).
    pub compilation: bool,
    /// Every track that landed, in disc/track order.
    pub tracks: Vec<TrackPayload>,
}

/// `data` for [`Event::AlbumImportedPartial`] — a monitored track of the album
/// still holds no file after the import.
///
/// A distinct event from [`AlbumImported`] so the subscriber never treats an
/// incomplete album as complete. `tracks` lists what landed; `missing` lists
/// the `(disc, track)` slots of every monitored track that holds no file after
/// the import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumImportedPartial {
    /// Library album id.
    pub album_id: i64,
    /// Album title.
    pub album: String,
    /// Library artist id.
    pub artist_id: i64,
    /// Album artist (the V/A sentinel artist for a compilation).
    pub artist: String,
    /// MusicBrainz release-group id of the album, when linked.
    pub release_group_mbid: Option<String>,
    /// Whether the album is a compilation (filed under `Compilations/`).
    pub compilation: bool,
    /// The tracks that landed, in disc/track order.
    pub tracks: Vec<TrackPayload>,
    /// The `(disc, track)` slots of monitored tracks that hold no file after the
    /// import.
    pub missing: Vec<MissingTrack>,
}

/// A monitored track that holds no file after the import, named by its
/// `(disc, track)` slot and title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MissingTrack {
    /// Disc number of the missing track.
    pub disc: u16,
    /// Track number of the missing track.
    pub track: u16,
    /// Title of the missing track.
    pub title: String,
}

/// `data` for [`Event::TrackImportConflict`] — a music file hit a
/// non-overwritable destination collision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackImportConflict {
    /// Library album id.
    pub album_id: i64,
    /// Album title.
    pub album: String,
    /// MusicBrainz release-group id of the album, when linked.
    pub release_group_mbid: Option<String>,
    /// Source path of the file that could not be imported.
    pub source_path: String,
    /// Destination path that already exists with different content.
    pub destination_path: String,
}

/// `data` for [`Event::IndexerFailed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexerFailed {
    /// Operator-facing indexer name.
    pub indexer: String,
    /// Human-readable failure reason.
    pub reason: String,
}

/// `data` for [`Event::RequestCreated`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RequestCreated {
    /// Library request id.
    pub request_id: i64,
    /// TMDB id of the requested title, when known. A series requested by TVDB id
    /// with no TMDB cross-reference carries `None`.
    #[schema(value_type = Option<u32>)]
    pub tmdb_id: Option<TmdbId>,
    /// Title of the requested media.
    pub title: String,
    /// Which library the request targets.
    #[schema(value_type = String)]
    pub media_type: MediaType,
    /// The `users` id of the user who submitted the request.
    pub requested_by: String,
}

/// `data` for [`Event::RequestApproved`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RequestApproved {
    /// Library request id.
    pub request_id: i64,
    /// TMDB id of the approved title, when known. A series approved by TVDB id
    /// with no TMDB cross-reference carries `None`.
    #[schema(value_type = Option<u32>)]
    pub tmdb_id: Option<TmdbId>,
    /// Title of the approved media.
    pub title: String,
    /// Which library the request targets.
    #[schema(value_type = String)]
    pub media_type: MediaType,
    /// Identifier of whoever approved (operator or `"auto"`).
    pub approved_by: String,
}

/// `data` for [`Event::RequestDeclined`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RequestDeclined {
    /// Library request id.
    pub request_id: i64,
    /// TMDB id of the declined title, when known. A series declined by TVDB id
    /// with no TMDB cross-reference carries `None`.
    #[schema(value_type = Option<u32>)]
    pub tmdb_id: Option<TmdbId>,
    /// Title of the declined media.
    pub title: String,
    /// Which library the request targets.
    #[schema(value_type = String)]
    pub media_type: MediaType,
    /// Identifier of whoever declined.
    pub declined_by: String,
    /// Reason recorded on the decline, when one was given.
    pub reason: Option<String>,
}

/// `data` for [`Event::RequestCompleted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RequestCompleted {
    /// Library request id.
    pub request_id: i64,
    /// TMDB id of the completed title, when known. A series completed by TVDB id
    /// with no TMDB cross-reference carries `None`.
    #[schema(value_type = Option<u32>)]
    pub tmdb_id: Option<TmdbId>,
    /// Title of the completed media.
    pub title: String,
    /// Which library the request targets.
    #[schema(value_type = String)]
    pub media_type: MediaType,
}

/// One movie removed (or planned for removal) by a cleanup run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanedMovie {
    /// The library row id the movie had before deletion.
    pub movie_id: i64,
    /// Display title.
    pub title: String,
    /// Total bytes of the on-disk files removed (or that would be removed).
    pub bytes: u64,
}

/// One episode cleaned (or planned) by a cleanup run: unmonitored, with
/// its file removed when no un-eligible sibling shares it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanedEpisode {
    /// The owning series' library row id (the series itself stays tracked).
    pub series_id: i64,
    /// The owning series' display title.
    pub series_title: String,
    /// Season number.
    pub season: u16,
    /// Episode number within the season.
    pub episode: u16,
    /// Whether the episode's file was (or would be) removed — `false` when a
    /// shared multi-episode file backs an episode outside the eligible set.
    pub file_deleted: bool,
    /// Total bytes of the on-disk files removed (or that would be removed).
    pub bytes: u64,
}

/// `data` for [`Event::MediaCleaned`] — one watched-media cleanup run.
///
/// `mode` is `report` (planned only, nothing touched) or `execute`. `skipped`
/// counts eligible watch groups that could not be safely resolved to a library
/// item (ambiguous or missing match — the safe-fail path). `reason` is set
/// when the run stopped with nothing planned (e.g. Plex unreachable); such a
/// run still emits, so a missing event never reads as "nothing was eligible".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaCleaned {
    /// UTC date the run was anchored to, `YYYY-MM-DD`.
    pub date: String,
    /// `report` or `execute`.
    pub mode: String,
    /// Movies removed (or planned).
    pub movies: Vec<CleanedMovie>,
    /// Episodes cleaned (or planned).
    pub episodes: Vec<CleanedEpisode>,
    /// Eligible watch groups skipped because they did not resolve safely.
    pub skipped: u32,
    /// Why the run stopped with nothing planned, as one sentence for the
    /// operator, else `None`.
    pub reason: Option<String>,
}

/// A typed domain event.
///
/// Each variant carries the payload that becomes the CloudEvents envelope
/// `data`; [`Self::event_type`] yields the matching `type` string and
/// [`Self::subject`] the per-event `subject`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Event {
    /// A release was sent to the download client.
    MediaGrabbed(MediaGrabbed),
    /// A file was moved into the library.
    MediaImported(MediaImported),
    /// A library file was replaced with a better-quality release.
    MediaUpgraded(MediaUpgraded),
    /// An import hit a non-overwritable destination collision.
    MediaImportConflict(MediaImportConflict),
    /// A TV episode release was sent to the download client.
    EpisodeGrabbed(EpisodeGrabbed),
    /// A TV episode file was moved into the library.
    EpisodeImported(EpisodeImported),
    /// A TV episode file was replaced with a better-quality release.
    EpisodeUpgraded(EpisodeUpgraded),
    /// A TV episode import hit a non-overwritable destination collision.
    EpisodeImportConflict(EpisodeImportConflict),
    /// A music album release was sent to the download client.
    AlbumGrabbed(AlbumGrabbed),
    /// A complete music album landed (album grain — one per album).
    AlbumImported(AlbumImported),
    /// Only some of a music album's monitored tracks landed.
    AlbumImportedPartial(AlbumImportedPartial),
    /// A music track import hit a non-overwritable destination collision.
    TrackImportConflict(TrackImportConflict),
    /// An indexer became unhealthy.
    IndexerFailed(IndexerFailed),
    /// A user submitted a request.
    RequestCreated(RequestCreated),
    /// A request was approved.
    RequestApproved(RequestApproved),
    /// A request was declined.
    RequestDeclined(RequestDeclined),
    /// An approved request was fully satisfied by an import.
    RequestCompleted(RequestCompleted),
    /// A watched-media cleanup run completed.
    MediaCleaned(MediaCleaned),
}

// `subject` prefix for movie-scoped events: `movie/<id>`.
const SUBJECT_MOVIE: &str = "movie";
// `subject` prefix for series-scoped events: `series/<id>/S{NN}E{MM}…`.
const SUBJECT_SERIES: &str = "series";
// `subject` prefix for request-scoped events: `request/<id>`.
const SUBJECT_REQUEST: &str = "request";
// Unlike the slash-delimited movie/series subjects, the music album subject is the literal `mb_id:` prefix joined to the release-group uuid with no slash — the contract the external `enhance-album.sh` subscriber matches on.
const SUBJECT_ALBUM_MBID_PREFIX: &str = "mb_id:";
// `subject` prefix for indexer-scoped events: `indexer/<name>`.
const SUBJECT_INDEXER: &str = "indexer";
// `subject` prefix for cleanup-run events: `cleanup/<date>`.
const SUBJECT_CLEANUP: &str = "cleanup";

impl Event {
    /// The CloudEvents `type` string for this event. An episode, album or
    /// track counterpart of a movie event (grabbed, imported, upgraded, import
    /// conflict) shares its `cider.media.*` type; its `subject` and `data`
    /// carry its scope.
    #[must_use]
    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::MediaGrabbed(_) | Self::EpisodeGrabbed(_) | Self::AlbumGrabbed(_) => {
                TYPE_MEDIA_GRABBED
            }
            Self::MediaImported(_) | Self::EpisodeImported(_) | Self::AlbumImported(_) => {
                TYPE_MEDIA_IMPORTED
            }
            Self::MediaUpgraded(_) | Self::EpisodeUpgraded(_) => TYPE_MEDIA_UPGRADED,
            Self::MediaImportConflict(_)
            | Self::EpisodeImportConflict(_)
            | Self::TrackImportConflict(_) => TYPE_MEDIA_IMPORT_CONFLICT,
            Self::AlbumImportedPartial(_) => TYPE_ALBUM_IMPORTED_PARTIAL,
            Self::IndexerFailed(_) => TYPE_INDEXER_FAILED,
            Self::RequestCreated(_) => TYPE_REQUEST_CREATED,
            Self::RequestApproved(_) => TYPE_REQUEST_APPROVED,
            Self::RequestDeclined(_) => TYPE_REQUEST_DECLINED,
            Self::RequestCompleted(_) => TYPE_REQUEST_COMPLETED,
            Self::MediaCleaned(_) => TYPE_MEDIA_CLEANED,
        }
    }

    /// The CloudEvents `subject` for this event — the entity the event is
    /// about, e.g. `movie/12345` or `indexer/nzbgeek`.
    #[must_use]
    pub fn subject(&self) -> String {
        match self {
            Self::MediaGrabbed(p) => format!("{SUBJECT_MOVIE}/{}", p.movie_id),
            Self::MediaImported(p) => format!("{SUBJECT_MOVIE}/{}", p.movie_id),
            Self::MediaUpgraded(p) => format!("{SUBJECT_MOVIE}/{}", p.movie_id),
            Self::MediaImportConflict(p) => format!("{SUBJECT_MOVIE}/{}", p.movie_id),
            Self::EpisodeGrabbed(p) => episode_subject(p.series_id, p.season, &p.episodes),
            Self::EpisodeImported(p) => episode_subject(p.series_id, p.season, &p.episodes),
            Self::EpisodeUpgraded(p) => episode_subject(p.series_id, p.season, &p.episodes),
            Self::EpisodeImportConflict(p) => episode_subject(p.series_id, p.season, &p.episodes),
            Self::AlbumGrabbed(p) => album_subject(p.release_group_mbid.as_deref()),
            Self::AlbumImported(p) => album_subject(p.release_group_mbid.as_deref()),
            Self::AlbumImportedPartial(p) => album_subject(p.release_group_mbid.as_deref()),
            Self::TrackImportConflict(p) => album_subject(p.release_group_mbid.as_deref()),
            Self::IndexerFailed(p) => format!("{SUBJECT_INDEXER}/{}", p.indexer),
            Self::RequestCreated(p) => format!("{SUBJECT_REQUEST}/{}", p.request_id),
            Self::RequestApproved(p) => format!("{SUBJECT_REQUEST}/{}", p.request_id),
            Self::RequestDeclined(p) => format!("{SUBJECT_REQUEST}/{}", p.request_id),
            Self::RequestCompleted(p) => format!("{SUBJECT_REQUEST}/{}", p.request_id),
            Self::MediaCleaned(p) => format!("{SUBJECT_CLEANUP}/{}", p.date),
        }
    }

    /// Serialize this event's payload to its `data` JSON value.
    ///
    /// # Errors
    /// Returns [`serde_json::Error`] only if a payload field fails to
    /// serialize — unreachable for these plain DTOs, surfaced as a typed error
    /// rather than an `expect` to honour the crate's no-panic rule.
    pub fn data(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

// The `S{NN}E{MM}` tag is rendered by [`cider_core::format_season_episode_tag`] so the event `subject`, the file name, and the pipeline's log tags all share one definition.
fn episode_subject(series_id: i64, season: u16, episodes: &[u16]) -> String {
    if episodes.is_empty() {
        return format!("{SUBJECT_SERIES}/{series_id}");
    }
    let tag = cider_core::format_season_episode_tag(season, episodes);
    format!("{SUBJECT_SERIES}/{series_id}/{tag}")
}

// The literal `mb_id:` prefix joined to the release-group uuid (e.g. `mb_id:89ad4ac3-…`), the contract the external album subscriber matches on.
fn album_subject(release_group_mbid: Option<&str>) -> String {
    format!(
        "{SUBJECT_ALBUM_MBID_PREFIX}{}",
        release_group_mbid.unwrap_or("")
    )
}

/// Build a [`FilePayload`] from a library [`cider_core::MovieFile`]'s shape.
impl FilePayload {
    #[must_use]
    pub const fn new(path: String, size_bytes: u64, quality: QualityTier) -> Self {
        Self {
            path,
            size_bytes,
            quality,
        }
    }
}

#[cfg(test)]
mod test;
