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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        AlbumGrabbed, AlbumImported, AlbumImportedPartial, CleanedEpisode, CleanedMovie,
        EpisodeFilePayload, EpisodeGrabbed, EpisodeImportConflict, EpisodeImported,
        EpisodeUpgraded, Event, FilePayload, IndexerFailed, MediaCleaned, MediaGrabbed,
        MediaImportConflict, MediaImported, MediaUpgraded, MissingTrack, RequestApproved,
        RequestCompleted, RequestCreated, RequestDeclined, TYPE_INDEXER_FAILED, TYPE_MEDIA_CLEANED,
        TYPE_MEDIA_GRABBED, TYPE_MEDIA_IMPORT_CONFLICT, TYPE_MEDIA_IMPORTED, TYPE_MEDIA_UPGRADED,
        TYPE_REQUEST_APPROVED, TYPE_REQUEST_COMPLETED, TYPE_REQUEST_CREATED, TYPE_REQUEST_DECLINED,
        TrackImportConflict, TrackPayload,
    };
    use cider_core::{MediaType, QualityTier, TmdbId};
    use serde::Serialize;
    use serde_json::Value;

    fn tmdb() -> TmdbId {
        TmdbId::try_from(550_i64).expect("valid tmdb id")
    }

    fn imported() -> Event {
        Event::MediaImported(MediaImported {
            movie_id: 42,
            tmdb_id: tmdb(),
            title: "Fight Club".to_owned(),
            year: Some(1999),
            file: FilePayload::new(
                "/library/Fight Club (1999)/Fight Club (1999) Bluray-1080p.mkv".to_owned(),
                12_345_678_901,
                QualityTier::BluRay1080p,
            ),
        })
    }

    #[test]
    fn media_cleaned_event_type_and_subject() {
        let event = |mode: &str| {
            Event::MediaCleaned(MediaCleaned {
                date: "2026-07-06".to_owned(),
                mode: mode.to_owned(),
                movies: Vec::new(),
                episodes: Vec::new(),
                skipped: 0,
                reason: None,
            })
        };
        assert_eq!(TYPE_MEDIA_CLEANED, event("report").event_type());
        assert_eq!("cleanup/2026-07-06", event("execute").subject());
    }

    #[test]
    fn event_type_strings_match_adr_0014() {
        assert_eq!(TYPE_MEDIA_IMPORTED, imported().event_type());
        assert_eq!(
            TYPE_MEDIA_GRABBED,
            Event::MediaGrabbed(MediaGrabbed {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                year: None,
                release_name: "r".to_owned(),
                quality: QualityTier::WebDl1080p,
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_MEDIA_UPGRADED,
            Event::MediaUpgraded(MediaUpgraded {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                year: None,
                file: FilePayload::new("p".to_owned(), 1, QualityTier::BluRay1080p),
                previous_quality: QualityTier::WebDl720p,
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_MEDIA_IMPORT_CONFLICT,
            Event::MediaImportConflict(MediaImportConflict {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                source_path: "s".to_owned(),
                destination_path: "d".to_owned(),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_INDEXER_FAILED,
            Event::IndexerFailed(IndexerFailed {
                indexer: "nzbgeek".to_owned(),
                reason: "timeout".to_owned(),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_REQUEST_CREATED,
            Event::RequestCreated(RequestCreated {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
                requested_by: "alice".to_owned(),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_REQUEST_APPROVED,
            Event::RequestApproved(RequestApproved {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
                approved_by: "auto".to_owned(),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_REQUEST_DECLINED,
            Event::RequestDeclined(RequestDeclined {
                request_id: 7,
                tmdb_id: None,
                title: "t".to_owned(),
                media_type: MediaType::Tv,
                declined_by: "admin".to_owned(),
                reason: Some("out of scope".to_owned()),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_REQUEST_COMPLETED,
            Event::RequestCompleted(RequestCompleted {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
            })
            .event_type(),
        );
    }

    #[test]
    fn subject_is_entity_scoped() {
        assert_eq!("movie/42", imported().subject());
        assert_eq!(
            "indexer/nzbgeek",
            Event::IndexerFailed(IndexerFailed {
                indexer: "nzbgeek".to_owned(),
                reason: "x".to_owned(),
            })
            .subject(),
        );
        assert_eq!(
            "request/7",
            Event::RequestCreated(RequestCreated {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
                requested_by: "alice".to_owned(),
            })
            .subject(),
        );
        assert_eq!(
            "request/9",
            Event::RequestCompleted(RequestCompleted {
                request_id: 9,
                tmdb_id: None,
                title: "t".to_owned(),
                media_type: MediaType::Tv,
            })
            .subject(),
        );
    }

    #[test]
    fn data_serializes_payload_fields() {
        let data = imported().data().expect("serialize data");
        assert_eq!(42, data["movie_id"].as_i64().expect("movie_id"));
        assert_eq!(550, data["tmdb_id"].as_i64().expect("tmdb_id"));
        assert_eq!("Fight Club", data["title"].as_str().expect("title"));
        assert_eq!(1999, data["year"].as_i64().expect("year"));
        assert_eq!(
            12_345_678_901_u64,
            data["file"]["size_bytes"].as_u64().expect("size_bytes"),
        );
    }

    struct Case {
        data: Value,
        event: Event,
    }

    fn case<T>(payload: T, wrap: fn(T) -> Event) -> Case
    where
        T: Serialize,
    {
        Case {
            data: serde_json::to_value(&payload).expect("payload serializes"),
            event: wrap(payload),
        }
    }

    fn movie_cases() -> Vec<Case> {
        let file = FilePayload::new("p".to_owned(), 1, QualityTier::BluRay1080p);
        vec![
            case(
                MediaGrabbed {
                    movie_id: 1,
                    tmdb_id: tmdb(),
                    title: "t".to_owned(),
                    year: Some(1999),
                    release_name: "r".to_owned(),
                    quality: QualityTier::WebDl1080p,
                },
                Event::MediaGrabbed,
            ),
            case(
                MediaImported {
                    movie_id: 1,
                    tmdb_id: tmdb(),
                    title: "t".to_owned(),
                    year: None,
                    file: file.clone(),
                },
                Event::MediaImported,
            ),
            case(
                MediaUpgraded {
                    movie_id: 1,
                    tmdb_id: tmdb(),
                    title: "t".to_owned(),
                    year: Some(1999),
                    file,
                    previous_quality: QualityTier::WebDl720p,
                },
                Event::MediaUpgraded,
            ),
            case(
                MediaImportConflict {
                    movie_id: 1,
                    tmdb_id: tmdb(),
                    title: "t".to_owned(),
                    source_path: "s".to_owned(),
                    destination_path: "d".to_owned(),
                },
                Event::MediaImportConflict,
            ),
        ]
    }

    fn episode_cases() -> Vec<Case> {
        let file = EpisodeFilePayload::new("e".to_owned(), 2, Some(QualityTier::WebDl720p));
        vec![
            case(
                EpisodeGrabbed {
                    series_id: 2,
                    series_title: "s".to_owned(),
                    season: 1,
                    episodes: vec![3, 4],
                    release_name: "r".to_owned(),
                    quality: None,
                },
                Event::EpisodeGrabbed,
            ),
            case(
                EpisodeImported {
                    series_id: 2,
                    series_title: "s".to_owned(),
                    season: 1,
                    episodes: vec![3],
                    file: file.clone(),
                },
                Event::EpisodeImported,
            ),
            case(
                EpisodeUpgraded {
                    series_id: 2,
                    series_title: "s".to_owned(),
                    season: 1,
                    episodes: vec![3],
                    file,
                    previous_quality: Some(QualityTier::Sdtv),
                },
                Event::EpisodeUpgraded,
            ),
            case(
                EpisodeImportConflict {
                    series_id: 2,
                    series_title: "s".to_owned(),
                    season: 1,
                    episodes: vec![3],
                    source_path: "s".to_owned(),
                    destination_path: "d".to_owned(),
                },
                Event::EpisodeImportConflict,
            ),
        ]
    }

    fn album_cases() -> Vec<Case> {
        let track = TrackPayload::new(
            1,
            2,
            "t".to_owned(),
            Some("a".to_owned()),
            "f".to_owned(),
            3,
            Some(QualityTier::Flac),
        );
        let album_grabbed = AlbumGrabbed {
            album_id: 5,
            album: "a".to_owned(),
            artist_id: 6,
            artist: "b".to_owned(),
            release_group_mbid: Some("rg".to_owned()),
            release_name: "r".to_owned(),
            quality: Some(QualityTier::Flac),
        };
        let album_imported = AlbumImported {
            album_id: 5,
            album: "a".to_owned(),
            artist_id: 6,
            artist: "b".to_owned(),
            release_group_mbid: None,
            compilation: true,
            tracks: vec![track.clone()],
        };
        let album_imported_partial = AlbumImportedPartial {
            album_id: 5,
            album: "a".to_owned(),
            artist_id: 6,
            artist: "b".to_owned(),
            release_group_mbid: Some("rg".to_owned()),
            compilation: false,
            tracks: vec![track],
            missing: vec![MissingTrack {
                disc: 1,
                track: 3,
                title: "m".to_owned(),
            }],
        };
        let track_import_conflict = TrackImportConflict {
            album_id: 5,
            album: "a".to_owned(),
            release_group_mbid: Some("rg".to_owned()),
            source_path: "s".to_owned(),
            destination_path: "d".to_owned(),
        };
        vec![
            case(album_grabbed, Event::AlbumGrabbed),
            case(album_imported, Event::AlbumImported),
            case(album_imported_partial, Event::AlbumImportedPartial),
            case(track_import_conflict, Event::TrackImportConflict),
        ]
    }

    fn request_cases() -> Vec<Case> {
        vec![
            case(
                RequestCreated {
                    request_id: 7,
                    tmdb_id: Some(tmdb()),
                    title: "t".to_owned(),
                    media_type: MediaType::Movies,
                    requested_by: "u".to_owned(),
                },
                Event::RequestCreated,
            ),
            case(
                RequestApproved {
                    request_id: 7,
                    tmdb_id: None,
                    title: "t".to_owned(),
                    media_type: MediaType::Tv,
                    approved_by: "auto".to_owned(),
                },
                Event::RequestApproved,
            ),
            case(
                RequestDeclined {
                    request_id: 7,
                    tmdb_id: Some(tmdb()),
                    title: "t".to_owned(),
                    media_type: MediaType::Movies,
                    declined_by: "admin".to_owned(),
                    reason: Some("no".to_owned()),
                },
                Event::RequestDeclined,
            ),
            case(
                RequestCompleted {
                    request_id: 7,
                    tmdb_id: Some(tmdb()),
                    title: "t".to_owned(),
                    media_type: MediaType::Movies,
                },
                Event::RequestCompleted,
            ),
        ]
    }

    fn operational_cases() -> Vec<Case> {
        vec![
            case(
                IndexerFailed {
                    indexer: "i".to_owned(),
                    reason: "x".to_owned(),
                },
                Event::IndexerFailed,
            ),
            case(
                MediaCleaned {
                    date: "2026-07-06".to_owned(),
                    mode: "execute".to_owned(),
                    movies: vec![CleanedMovie {
                        movie_id: 1,
                        title: "t".to_owned(),
                        bytes: 9,
                    }],
                    episodes: vec![CleanedEpisode {
                        series_id: 2,
                        series_title: "s".to_owned(),
                        season: 1,
                        episode: 3,
                        file_deleted: true,
                        bytes: 8,
                    }],
                    skipped: 1,
                    reason: None,
                },
                Event::MediaCleaned,
            ),
        ]
    }

    #[test]
    fn each_event_data_is_its_payload_as_json() {
        let cases: Vec<Case> = [
            movie_cases(),
            episode_cases(),
            album_cases(),
            request_cases(),
            operational_cases(),
        ]
        .into_iter()
        .flatten()
        .collect();

        assert_eq!(18, cases.len(), "one case per event variant");
        assert_eq!(
            cases
                .iter()
                .map(|case| case.data.clone())
                .collect::<Vec<_>>(),
            cases
                .iter()
                .map(|case| case.event.data().expect("data serializes"))
                .collect::<Vec<_>>(),
            "every event's data is its payload serialized as it is",
        );
    }

    mod music {
        use super::super::{
            AlbumGrabbed, AlbumImported, AlbumImportedPartial, Event, MissingTrack,
            TYPE_ALBUM_IMPORTED_PARTIAL, TYPE_MEDIA_GRABBED, TYPE_MEDIA_IMPORTED,
            TrackImportConflict, TrackPayload,
        };
        use crate::glob::matches as glob_matches;
        use cider_core::QualityTier;

        const RG: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

        fn track(disc: u16, track: u16, quality: Option<QualityTier>) -> TrackPayload {
            TrackPayload::new(
                disc,
                track,
                format!("Track {track}"),
                None,
                format!("/music/Artist/Album (2020)/{disc:02}-{track:02} - Track {track}.flac"),
                41_000_000,
                quality,
            )
        }

        fn album_imported(release_group: Option<&str>) -> Event {
            Event::AlbumImported(AlbumImported {
                album_id: 7,
                album: "OK Computer".to_owned(),
                artist_id: 3,
                artist: "Radiohead".to_owned(),
                release_group_mbid: release_group.map(str::to_owned),
                compilation: false,
                tracks: vec![track(1, 1, Some(QualityTier::Flac)), track(1, 2, None)],
            })
        }

        #[test]
        fn album_grabbed_is_a_media_grab_scoped_to_the_album() {
            let grabbed = Event::AlbumGrabbed(AlbumGrabbed {
                album_id: 7,
                album: "OK Computer".to_owned(),
                artist_id: 3,
                artist: "Radiohead".to_owned(),
                release_group_mbid: Some(RG.to_owned()),
                release_name: "Radiohead - OK Computer (1997) [FLAC]".to_owned(),
                quality: Some(QualityTier::Flac),
            });
            assert_eq!(
                (
                    TYPE_MEDIA_GRABBED,
                    format!("mb_id:{RG}"),
                    serde_json::json!({
                        "album_id": 7,
                        "album": "OK Computer",
                        "artist_id": 3,
                        "artist": "Radiohead",
                        "release_group_mbid": RG,
                        "release_name": "Radiohead - OK Computer (1997) [FLAC]",
                        "quality": "Flac",
                    }),
                ),
                (
                    grabbed.event_type(),
                    grabbed.subject(),
                    grabbed.data().expect("data serializes"),
                ),
            );
        }

        #[test]
        fn an_album_grab_of_no_known_tier_serializes_quality_null() {
            let grabbed = Event::AlbumGrabbed(AlbumGrabbed {
                album_id: 7,
                album: "OK Computer".to_owned(),
                artist_id: 3,
                artist: "Radiohead".to_owned(),
                release_group_mbid: Some(RG.to_owned()),
                release_name: "Radiohead - OK Computer (1997)".to_owned(),
                quality: None,
            });
            assert!(
                grabbed.data().expect("data serializes")["quality"].is_null(),
                "an unclassified grab serializes quality: null",
            );
        }

        #[test]
        fn album_imported_reuses_the_media_imported_cloudevent_type() {
            assert_eq!(TYPE_MEDIA_IMPORTED, album_imported(Some(RG)).event_type());
        }

        #[test]
        fn album_subject_is_exactly_mb_id_colon_uuid() {
            // The external enhance-album.sh subscriber matches this exact string.
            assert_eq!(format!("mb_id:{RG}"), album_imported(Some(RG)).subject());
        }

        #[test]
        fn album_subject_with_no_release_group_is_bare_prefix() {
            assert_eq!("mb_id:", album_imported(None).subject());
        }

        #[test]
        fn music_glob_filter_matches_the_album_subject_family() {
            // A subscriber filters on event TYPE (cider.media.*), and may inspect
            // the subject. Assert the media-family glob the album event reuses
            // matches its type, and an `mb_id:*` subject glob matches the subject.
            let event = album_imported(Some(RG));
            assert!(
                glob_matches("cider.media.*", event.event_type()),
                "the album import reuses the cider.media.* type family",
            );
            assert!(
                glob_matches("mb_id:*", &event.subject()),
                "an mb_id:* subject glob matches the album subject",
            );
            assert!(
                glob_matches(&format!("mb_id:{RG}"), &event.subject()),
                "the exact subject matches with no wildcard",
            );
        }

        #[test]
        fn track_with_no_quality_serializes_quality_null_without_panic() {
            // track_files.quality is Option<QualityTier>; a None must serialize as
            // JSON null, never an invented "Unknown".
            let data = album_imported(Some(RG))
                .data()
                .expect("serialize album data");
            let tracks = data["tracks"].as_array().expect("tracks array");
            assert_eq!(2, tracks.len());
            assert_eq!(
                "Flac",
                tracks[0]["quality"].as_str().expect("track 1 quality")
            );
            assert!(
                tracks[1]["quality"].is_null(),
                "an unclassified track serializes quality: null",
            );
        }

        #[test]
        fn album_data_carries_album_artist_and_tracks() {
            let data = album_imported(Some(RG)).data().expect("data");
            assert_eq!("OK Computer", data["album"].as_str().expect("album"));
            assert_eq!("Radiohead", data["artist"].as_str().expect("artist"));
            assert_eq!(RG, data["release_group_mbid"].as_str().expect("rg"));
            assert!(!data["compilation"].as_bool().expect("compilation"));
            assert_eq!(2, data["tracks"].as_array().expect("tracks").len());
        }

        #[test]
        fn partial_import_uses_its_own_type_and_lists_missing() {
            let partial = Event::AlbumImportedPartial(AlbumImportedPartial {
                album_id: 7,
                album: "OK Computer".to_owned(),
                artist_id: 3,
                artist: "Radiohead".to_owned(),
                release_group_mbid: Some(RG.to_owned()),
                compilation: false,
                tracks: vec![track(1, 1, Some(QualityTier::Flac))],
                missing: vec![MissingTrack {
                    disc: 1,
                    track: 2,
                    title: "Paranoid Android".to_owned(),
                }],
            });
            assert_eq!(TYPE_ALBUM_IMPORTED_PARTIAL, partial.event_type());
            assert_ne!(
                TYPE_MEDIA_IMPORTED,
                partial.event_type(),
                "a partial import is NOT the full imported type",
            );
            assert_eq!(format!("mb_id:{RG}"), partial.subject());
            let data = partial.data().expect("partial data");
            let missing = data["missing"].as_array().expect("missing array");
            assert_eq!(1, missing.len());
            assert_eq!(
                2,
                missing[0]["track"].as_i64().expect("missing track number")
            );
            assert_eq!(
                "Paranoid Android",
                missing[0]["title"].as_str().expect("missing title"),
            );
        }

        #[test]
        fn compilation_album_marks_the_flag_and_per_track_artist() {
            let comp = Event::AlbumImported(AlbumImported {
                album_id: 9,
                album: "Now That's Music 1".to_owned(),
                artist_id: 1,
                artist: "Various Artists".to_owned(),
                release_group_mbid: Some(RG.to_owned()),
                compilation: true,
                tracks: vec![TrackPayload::new(
                    1,
                    1,
                    "A Hit".to_owned(),
                    Some("Some Band".to_owned()),
                    "/music/Compilations/Now (2020)/01-01 - Some Band - A Hit.flac".to_owned(),
                    1_000,
                    Some(QualityTier::Flac),
                )],
            });
            let data = comp.data().expect("data");
            assert!(data["compilation"].as_bool().expect("compilation flag"));
            assert_eq!(
                "Some Band",
                data["tracks"][0]["artist"]
                    .as_str()
                    .expect("per-track artist"),
                "a compilation carries the per-track artist in the payload",
            );
        }

        #[test]
        fn track_conflict_reuses_the_conflict_type_and_album_subject() {
            use super::super::TYPE_MEDIA_IMPORT_CONFLICT;
            let conflict = Event::TrackImportConflict(TrackImportConflict {
                album_id: 7,
                album: "OK Computer".to_owned(),
                release_group_mbid: Some(RG.to_owned()),
                source_path: "/dl/06.flac".to_owned(),
                destination_path: "/music/Radiohead/OK Computer (1997)/01-06 - X.flac".to_owned(),
            });
            assert_eq!(TYPE_MEDIA_IMPORT_CONFLICT, conflict.event_type());
            assert_eq!(format!("mb_id:{RG}"), conflict.subject());
        }
    }

    mod tv {
        use super::super::{
            EpisodeFilePayload, EpisodeGrabbed, EpisodeImportConflict, EpisodeImported,
            EpisodeUpgraded, Event, TYPE_MEDIA_GRABBED, TYPE_MEDIA_IMPORT_CONFLICT,
            TYPE_MEDIA_IMPORTED, TYPE_MEDIA_UPGRADED,
        };
        use cider_core::QualityTier;

        fn episode_imported(episodes: Vec<u16>) -> Event {
            Event::EpisodeImported(EpisodeImported {
                series_id: 7,
                series_title: "Breaking Bad".to_owned(),
                season: 3,
                episodes,
                file: EpisodeFilePayload::new(
                    "/tv/Breaking Bad/Season 03/Breaking Bad - S03E07.mkv".to_owned(),
                    9_001,
                    Some(QualityTier::WebDl1080p),
                ),
            })
        }

        #[test]
        fn episode_events_reuse_the_media_cloudevent_types() {
            assert_eq!(TYPE_MEDIA_IMPORTED, episode_imported(vec![7]).event_type());
            assert_eq!(
                TYPE_MEDIA_UPGRADED,
                Event::EpisodeUpgraded(EpisodeUpgraded {
                    series_id: 7,
                    series_title: "S".to_owned(),
                    season: 1,
                    episodes: vec![1],
                    file: EpisodeFilePayload::new("p".to_owned(), 1, None),
                    previous_quality: Some(QualityTier::WebDl720p),
                })
                .event_type(),
            );
            assert_eq!(
                TYPE_MEDIA_IMPORT_CONFLICT,
                Event::EpisodeImportConflict(EpisodeImportConflict {
                    series_id: 7,
                    series_title: "S".to_owned(),
                    season: 1,
                    episodes: vec![1],
                    source_path: "s".to_owned(),
                    destination_path: "d".to_owned(),
                })
                .event_type(),
            );
        }

        fn episode_grabbed(episodes: Vec<u16>) -> Event {
            Event::EpisodeGrabbed(EpisodeGrabbed {
                series_id: 7,
                series_title: "Breaking Bad".to_owned(),
                season: 3,
                episodes,
                release_name: "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP".to_owned(),
                quality: Some(QualityTier::WebDl1080p),
            })
        }

        #[test]
        fn episode_grabbed_reuses_the_media_grabbed_cloudevent_type() {
            assert_eq!(TYPE_MEDIA_GRABBED, episode_grabbed(vec![7]).event_type());
        }

        #[test]
        fn episode_grabbed_subject_is_series_scoped() {
            assert_eq!("series/7/S03E07", episode_grabbed(vec![7]).subject());
            assert_eq!("series/7/S03E07-E08", episode_grabbed(vec![7, 8]).subject(),);
        }

        #[test]
        fn episode_grabbed_data_serializes_the_tv_scope() {
            let data = episode_grabbed(vec![7]).data().expect("data");
            assert_eq!(7, data["series_id"].as_i64().expect("series_id"));
            assert_eq!(3, data["season"].as_i64().expect("season"));
            assert_eq!(
                "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP",
                data["release_name"].as_str().expect("release_name"),
            );
            assert_eq!("WebDl1080p", data["quality"].as_str().expect("quality"));
        }

        #[test]
        fn single_episode_subject_is_series_id_sxxeyy() {
            assert_eq!("series/7/S03E07", episode_imported(vec![7]).subject());
        }

        #[test]
        fn multi_episode_subject_appends_each_episode() {
            assert_eq!(
                "series/7/S03E07-E08-E09",
                episode_imported(vec![7, 8, 9]).subject(),
            );
        }

        #[test]
        fn special_subject_uses_season_zero() {
            let special = Event::EpisodeImported(EpisodeImported {
                series_id: 7,
                series_title: "S".to_owned(),
                season: 0,
                episodes: vec![1],
                file: EpisodeFilePayload::new("p".to_owned(), 1, None),
            });
            assert_eq!("series/7/S00E01", special.subject());
        }

        #[test]
        fn episode_data_serializes_the_tv_scope() {
            let data = episode_imported(vec![7, 8]).data().expect("data");
            assert_eq!(7, data["series_id"].as_i64().expect("series_id"));
            assert_eq!(3, data["season"].as_i64().expect("season"));
            assert_eq!(
                vec![7_i64, 8],
                data["episodes"]
                    .as_array()
                    .expect("episodes")
                    .iter()
                    .map(|v| v.as_i64().expect("number"))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(
                "WebDl1080p",
                data["file"]["quality"].as_str().expect("quality"),
            );
        }

        #[test]
        fn an_upgrade_serializes_both_tiers_by_their_names() {
            let data = Event::EpisodeUpgraded(EpisodeUpgraded {
                series_id: 7,
                series_title: "S".to_owned(),
                season: 1,
                episodes: vec![1],
                file: EpisodeFilePayload::new("p".to_owned(), 1, Some(QualityTier::WebDl1080p)),
                previous_quality: Some(QualityTier::WebDl720p),
            })
            .data()
            .expect("data");
            assert_eq!(
                (
                    serde_json::json!("WebDl1080p"),
                    serde_json::json!("WebDl720p"),
                ),
                (
                    data["file"]["quality"].clone(),
                    data["previous_quality"].clone()
                ),
            );
        }

        #[test]
        fn episode_payloads_of_no_known_tier_serialize_quality_null() {
            let grabbed = Event::EpisodeGrabbed(EpisodeGrabbed {
                series_id: 7,
                series_title: "Breaking Bad".to_owned(),
                season: 3,
                episodes: vec![7],
                release_name: "Breaking.Bad.S03E07.x264-GROUP".to_owned(),
                quality: None,
            })
            .data()
            .expect("grabbed data");
            let upgraded = Event::EpisodeUpgraded(EpisodeUpgraded {
                series_id: 7,
                series_title: "S".to_owned(),
                season: 1,
                episodes: vec![1],
                file: EpisodeFilePayload::new("p".to_owned(), 1, None),
                previous_quality: None,
            })
            .data()
            .expect("upgraded data");
            assert_eq!(
                (true, true, true),
                (
                    grabbed["quality"].is_null(),
                    upgraded["file"]["quality"].is_null(),
                    upgraded["previous_quality"].is_null(),
                ),
                "an unclassified tier serializes as null, never as Unknown",
            );
        }
    }
}
