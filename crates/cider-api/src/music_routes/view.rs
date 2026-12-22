//! Wire-format DTOs for the music routes.
//!
//! None of these carries a secret.

use cider_common::rfc3339;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use std::collections::{HashMap, HashSet};

use cider_core::{
    Album, AlbumMetadataSearchResult, Artist, ArtistMetadataSearchResult, EditionExtra,
    LibraryState, MetadataProfile, MonitoredChild, ReleaseType, Track, TrackFile, TrackHistory,
    TrackHistoryKind, TrackState, album_state, rollup, track_state,
};
use cider_import::AlbumRescanSummary;
use cider_storage::repo::track_history::{FileNote, HistoryLine};
use cider_storage::{AlbumCounts, AlbumFileAggregate, AlbumTrackFacets, AlbumWithArtist};

use crate::acquisition_routes::view::LastSearchOutcomeView;
use crate::library_ref::{AlbumStanding, LibraryRefView};
use crate::library_state::LibraryStateView;
use crate::music_routes::port::{AlbumDetail, ArtistDetail};

/// The library state of one album leaf, from its track facets, release
/// date, and whether it has an in-flight grab.
pub(crate) fn album_library_state(
    album: &Album,
    facets: AlbumTrackFacets,
    is_downloading: bool,
    now: Timestamp,
) -> LibraryState {
    let has_tracks = 0 < facets.have || 0 < facets.missing;
    let all_tracks_have_files = facets.missing == 0;
    album_state(
        album.released_at,
        now,
        has_tracks,
        all_tracks_have_files,
        is_downloading,
    )
}

/// A monitored album whose state is `missing`.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MissingAlbumView {
    /// Surrogate primary key.
    pub id: i64,
    /// Album title.
    pub title: String,
    /// How many of its wanted tracks have no file.
    pub missing_tracks: u32,
}

impl MissingAlbumView {
    /// `album` in this view, or `None` when it is not monitored or `state` is
    /// not missing.
    pub(crate) fn of(album: &Album, facets: AlbumTrackFacets, state: LibraryState) -> Option<Self> {
        (album.monitored && state == LibraryState::Missing).then(|| Self {
            id: album.id,
            title: album.title.clone(),
            missing_tracks: facets.missing,
        })
    }
}

/// Read view of a tracked artist.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ArtistView {
    /// Surrogate primary key.
    pub id: i64,
    /// MusicBrainz id, when linked.
    pub mb_id: Option<String>,
    /// Display name.
    pub name: String,
    /// Sort name (e.g. "Beatles, The").
    pub sort_name: String,
    /// Whether the search loop includes this artist.
    pub monitored: bool,
    /// Metadata profile driving which release types are monitored.
    pub metadata_profile_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the artist's files live under.
    pub root_folder_id: i64,
    /// Absolute path of the artist's library folder, when laid down.
    pub path: Option<String>,
    /// When the artist was added (RFC3339).
    pub added_at: String,
    /// Last search-loop run (RFC3339), when ever.
    pub last_search_at: Option<String>,
    /// Total albums for the artist.
    pub album_count: u32,
    /// Monitored albums for the artist.
    pub monitored_album_count: u32,
    /// Albums with a counted track on disk, monitored or not.
    pub held_album_count: u32,
    /// Held albums with every counted track on disk.
    pub complete_album_count: u32,
    /// The monitored albums whose state is missing, title order.
    pub missing_albums: Vec<MissingAlbumView>,
    /// The artist's avatar: the Wikimedia Commons portrait when enrichment
    /// resolved one, else (on the list and detail reads) the newest album's
    /// cover. Null when neither exists.
    pub image_url: Option<String>,
    /// The unified library state: the worst of the artist's monitored
    /// albums' states under `downloading > missing > upcoming > available`.
    pub state: LibraryStateView,
}

impl ArtistView {
    pub(crate) fn with_counts(
        artist: Artist,
        counts: AlbumCounts,
        missing_albums: Vec<MissingAlbumView>,
        state: LibraryStateView,
    ) -> Self {
        Self {
            id: artist.id,
            mb_id: artist.mb_id.map(|id| id.as_str().to_owned()),
            name: artist.name,
            sort_name: artist.sort_name,
            monitored: artist.monitored,
            metadata_profile_id: artist.metadata_profile_id,
            quality_profile_id: artist.quality_profile_id,
            root_folder_id: artist.root_folder_id,
            path: artist.path,
            added_at: rfc3339::print(artist.added_at),
            last_search_at: artist.last_search_at.map(rfc3339::print),
            album_count: counts.total,
            monitored_album_count: counts.monitored,
            held_album_count: counts.held,
            complete_album_count: counts.complete,
            missing_albums,
            image_url: artist.image_url,
            state,
        }
    }
}

impl From<Artist> for ArtistView {
    /// Project an [`Artist`] with zero album counts and a neutral `available`
    /// state (a freshly-added artist has no albums, so its rollup is genuinely
    /// `available`).
    fn from(artist: Artist) -> Self {
        Self::with_counts(
            artist,
            AlbumCounts::default(),
            Vec::new(),
            LibraryStateView::Available,
        )
    }
}

/// Read view of one album.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AlbumView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning artist.
    pub artist_id: i64,
    /// MusicBrainz release-group id, when linked.
    pub mb_id: Option<String>,
    /// Album title.
    pub title: String,
    /// Release type (`Album`, `Ep`, `Single`, `Compilation`, `Live`,
    /// `Soundtrack`, `Other`).
    pub release_type: String,
    /// Release date (RFC3339), when known.
    pub released_at: Option<String>,
    /// Whether the search loop includes this album.
    pub monitored: bool,
    /// When cider stopped watching the album on its own because a grab's import
    /// brought every wanted track to its quality profile's cutoff (RFC3339),
    /// while that is why it is unmonitored; `null` for a monitored album, one
    /// cider never unmonitored, one monitored again since, and one unmonitored
    /// before this was recorded. `null` on the monitor-toggle
    /// response, which reads neither this nor `edition_judged_at`.
    #[schema(required = true)]
    pub auto_unmonitored_at: Option<String>,
    /// When the track refresh compared the album with its standard edition,
    /// marking optional the file-less tracks that are not on it (RFC3339);
    /// `null` until it has.
    #[schema(required = true)]
    pub edition_judged_at: Option<String>,
    /// Cover Art Archive front-cover URL, derived from `mb_id`; `None` until
    /// derived at album create or a rescan refresh.
    pub cover_art_url: Option<String>,
    /// Tracks on the album. A track made optional because it is not on the
    /// standard edition is not counted, unless every track is one.
    pub track_count: u32,
    /// Counted tracks with at least one imported file.
    pub have_track_count: u32,
    /// The unified library state of this album.
    pub state: LibraryStateView,
}

impl AlbumView {
    /// Project an [`Album`] carrying its track facets, computed
    /// [`LibraryStateView`], and its entries in `notes`.
    pub(crate) fn with_facets(
        album: Album,
        track_count: u32,
        have_track_count: u32,
        state: LibraryStateView,
        notes: &AlbumNotes,
    ) -> Self {
        Self {
            id: album.id,
            artist_id: album.artist_id,
            mb_id: album.mb_id.map(|id| id.as_str().to_owned()),
            auto_unmonitored_at: notes
                .auto_unmonitored_at
                .get(&album.id)
                .copied()
                .map(rfc3339::print),
            edition_judged_at: notes
                .edition_judged_at
                .get(&album.id)
                .copied()
                .map(rfc3339::print),
            title: album.title,
            release_type: release_type_str(album.release_type),
            released_at: album.released_at.map(rfc3339::print),
            monitored: album.monitored,
            cover_art_url: album.cover_art_url,
            track_count,
            have_track_count,
            state,
        }
    }
}

impl From<Album> for AlbumView {
    /// Project an [`Album`] with zero track facets, no notes and a neutral
    /// `upcoming` state. A newly-tracked album with no known
    /// tracks is `upcoming`.
    fn from(album: Album) -> Self {
        Self::with_facets(
            album,
            0,
            0,
            LibraryStateView::Upcoming,
            &AlbumNotes::default(),
        )
    }
}

/// The two album times the detail views carry, keyed by album id.
///
/// When cider unmonitored an album on its own (only for albums unmonitored now),
/// and when the track refresh compared it with its standard edition.
/// An album with no entry renders `null`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumNotes {
    /// When cider unmonitored each album on its own.
    pub auto_unmonitored_at: HashMap<i64, Timestamp>,
    /// When the track refresh compared each album with its standard edition.
    pub edition_judged_at: HashMap<i64, Timestamp>,
}

/// One album of the library-wide album list: the album, its artist, its
/// have/total track counts, and its dominant quality tier.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AlbumListItemView {
    /// Surrogate primary key.
    pub id: i64,
    /// Album title.
    pub title: String,
    /// Owning artist.
    pub artist_id: i64,
    /// Owning artist's display name.
    pub artist_name: String,
    /// Release date (RFC3339), when known.
    pub released_at: Option<String>,
    /// Whether the search loop includes this album.
    pub monitored: bool,
    /// Cover Art Archive front-cover URL, derived from `mb_id`; `None` until
    /// derived at album create or a rescan refresh.
    pub cover_art_url: Option<String>,
    /// Tracks on the album, an optional one (not on the standard edition) not
    /// counted unless every track is one.
    pub track_count: u32,
    /// Counted tracks with at least one imported file.
    pub have_track_count: u32,
    /// The dominant quality tier's storage-contract string, when any file is
    /// classified — the frontend maps it to a display label.
    pub quality: Option<String>,
    /// The unified library state of this album.
    pub state: LibraryStateView,
    /// When the automatic search last searched the album (RFC3339); `null` when
    /// it never did.
    #[schema(required = true)]
    pub last_search_at: Option<String>,
    /// How the album's last automatic or manual search ended; `null` when none
    /// was recorded.
    #[schema(required = true)]
    pub last_outcome: Option<LastSearchOutcomeView>,
}

impl AlbumListItemView {
    /// Project a listed album with its track facets, dominant quality string,
    /// computed [`LibraryStateView`] and last search outcome.
    pub(crate) fn from_parts(
        listed: AlbumWithArtist,
        facets: AlbumTrackFacets,
        quality: Option<String>,
        state: LibraryStateView,
        last_outcome: Option<LastSearchOutcomeView>,
    ) -> Self {
        let AlbumWithArtist {
            album,
            artist_name,
            last_search_at,
        } = listed;
        Self {
            id: album.id,
            title: album.title,
            artist_id: album.artist_id,
            artist_name,
            released_at: album.released_at.map(rfc3339::print),
            monitored: album.monitored,
            cover_art_url: album.cover_art_url,
            track_count: facets.total,
            have_track_count: facets.have,
            quality,
            state,
            last_search_at: last_search_at.map(rfc3339::print),
            last_outcome,
        }
    }
}

fn release_type_str(release_type: ReleaseType) -> String {
    release_type.as_str().to_owned()
}

fn history_kind_str(kind: TrackHistoryKind) -> String {
    kind.as_str().to_owned()
}

/// Read view of one track-history row.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TrackHistoryView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning track.
    pub track_id: i64,
    /// What happened (`grabbed`, `imported`, `upgraded`, `failed`, `deleted`).
    pub event: String,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// When the event occurred (RFC3339).
    pub created_at: String,
}

impl From<TrackHistory> for TrackHistoryView {
    fn from(history: TrackHistory) -> Self {
        Self {
            id: history.id,
            track_id: history.track_id,
            event: history_kind_str(history.kind),
            release_title: history.release_title,
            created_at: rfc3339::print(history.created_at),
        }
    }
}

/// One line of an artist's or album's History: an album's events of one kind and
/// release, or one file note, on one UTC day.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct HistoryLineView {
    pub album_id: i64,
    /// What happened (`grabbed`, `imported`, `upgraded`, `failed`, `deleted`).
    pub event: String,
    /// The release the line's events name; null when they name a file instead
    /// (an import, an upgrade, or a `note`) or nothing.
    #[schema(required = true)]
    pub release_title: Option<String>,
    /// What the line's file notes record, when its events carry one.
    #[schema(required = true)]
    pub note: Option<FileNoteView>,
    /// How many of the album's tracks it counts.
    pub track_count: u32,
    /// When its newest event happened (RFC3339).
    pub at: String,
}

impl From<HistoryLine> for HistoryLineView {
    fn from(line: HistoryLine) -> Self {
        Self {
            album_id: line.album_id,
            event: history_kind_str(line.kind),
            release_title: line.release_title,
            note: line.note.map(FileNoteView::from),
            track_count: line.track_count,
            at: rfc3339::print(line.at),
        }
    }
}

/// A History line's file note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = FileNote)]
pub enum FileNoteView {
    /// An import found another file at the track's destination.
    ImportConflict,
    /// The track's file left the disk without cider removing it.
    FileVanished,
}

impl From<FileNote> for FileNoteView {
    fn from(note: FileNote) -> Self {
        match note {
            FileNote::ImportConflict => Self::ImportConflict,
            FileNote::Vanished => Self::FileVanished,
        }
    }
}

/// Full artist-detail view: the artist, its discography, and its History.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ArtistDetailView {
    /// The tracked artist.
    pub artist: ArtistView,
    /// ISO 3166-1 alpha-2 country code, when known — the frontend maps the code
    /// to a display name. Detail-only (the list `ArtistView` omits it).
    pub country: Option<String>,
    /// Genres the metadata provider tags the artist with, provider order.
    /// Detail-only (the list `ArtistView` omits it).
    pub genres: Vec<String>,
    /// The artist's image, the same one the artists list shows: the Wikimedia
    /// Commons portrait when enrichment resolved one, else the newest album's
    /// cover. Null when neither exists.
    pub image_url: Option<String>,
    /// The artist's biography (English Wikipedia lead paragraph), when enrichment
    /// resolved one. Detail-only; null when absent.
    pub bio: Option<String>,
    /// The Wikipedia attribution URL for `Self::bio`, present iff `bio` is.
    /// Detail-only; null when absent.
    pub bio_source_url: Option<String>,
    /// The artist's albums (discography), title order.
    pub albums: Vec<AlbumView>,
    /// The artist's newest History lines, newest first.
    pub history: Vec<HistoryLineView>,
    /// Every album's `track_count`, summed.
    pub track_total: u32,
    /// Albums whose tracks are all backed by a file (and which have at least one
    /// track).
    pub complete_album_count: u32,
    /// The release types cider monitors when the artist puts out something new;
    /// empty when it brings nothing new.
    pub new_release_types: Vec<String>,
    /// Studio albums (type `Album`) the artist's discography lists that are not
    /// monitored and lack a track list or a wanted track's file: what
    /// `POST /api/artists/{id}/studio-albums` would monitor.
    pub studio_albums_lacking: u64,
}

impl ArtistDetailView {
    /// Assemble the artist-detail view, computing each album's [`LibraryStateView`]
    /// from its facets + the in-flight-grab overlay (`downloading_albums`) and the
    /// artist's own state as the rollup of its monitored albums. Each
    /// album carries its entries in `album_notes`.
    pub fn assemble(
        detail: ArtistDetail,
        downloading_albums: &HashSet<i64>,
        album_notes: &AlbumNotes,
        new_release_types: Vec<ReleaseType>,
        now: Timestamp,
    ) -> Self {
        let ArtistDetail {
            artist,
            albums,
            history,
            album_facets,
            studio_albums_lacking,
        } = detail;
        let country = artist.country.clone();
        let genres = artist.genres.clone();
        let image_url = artist.image_url.clone();
        let bio = artist.bio.clone();
        let bio_source_url = artist.bio_source_url.clone();
        let mut counts = AlbumCounts::default();
        let mut track_total: u32 = 0;
        let mut missing_albums = Vec::new();
        let mut album_views = Vec::with_capacity(albums.len());
        let mut monitored_children: Vec<MonitoredChild> = Vec::new();
        for album in albums {
            let facets = album_facets.get(&album.id).copied().unwrap_or_default();
            let held = 0 < facets.have;
            counts = AlbumCounts {
                total: counts.total.strict_add(1),
                monitored: counts.monitored.strict_add(album.monitored.into()),
                held: counts.held.strict_add(held.into()),
                complete: counts
                    .complete
                    .strict_add((held && facets.have == facets.total).into()),
            };
            track_total = track_total.saturating_add(facets.total);
            let is_downloading = downloading_albums.contains(&album.id);
            let album_state = album_library_state(&album, facets, is_downloading, now);
            missing_albums.extend(MissingAlbumView::of(&album, facets, album_state));
            monitored_children.push(MonitoredChild {
                state: album_state,
                monitored: album.monitored,
            });
            album_views.push(AlbumView::with_facets(
                album,
                facets.total,
                facets.have,
                album_state.into(),
                album_notes,
            ));
        }
        let artist_state = rollup(monitored_children).into();
        Self {
            artist: ArtistView::with_counts(artist, counts, missing_albums, artist_state),
            country,
            genres,
            image_url,
            bio,
            bio_source_url,
            albums: album_views,
            history: history.into_iter().map(HistoryLineView::from).collect(),
            track_total,
            complete_album_count: counts.complete,
            new_release_types: new_release_types
                .into_iter()
                .map(release_type_str)
                .collect(),
            studio_albums_lacking,
        }
    }
}

/// Read view of one track on an album's detail.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TrackView {
    /// Surrogate primary key — matches `TrackFileView::track_id`, the canonical
    /// key the UI joins a track to its file(s) on (replacing the fragile
    /// number+title heuristic that mis-joined multi-disc same-number-same-title
    /// tracks).
    pub id: i64,
    /// Track number within its disc.
    pub number: u16,
    /// Disc number within the album.
    pub disc_number: u16,
    /// Track title.
    pub title: String,
    /// Track length in milliseconds, when known.
    pub duration_ms: Option<i64>,
    /// Whether at least one imported file backs this track.
    pub has_file: bool,
    /// The state of this track: file → available; else an `optional`
    /// `edition_extra` → optional; else its album's in-flight grab →
    /// downloading; else missing.
    pub state: TrackStateView,
    /// The track's standing when it is not on the album's standard edition;
    /// `null` for a track on it. An `optional` track without a file is not
    /// wanted: it does not make the album missing and is never searched for.
    pub edition_extra: Option<EditionExtraView>,
}

/// The state of one track row on the wire: the `LibraryState` values a track
/// can take (never `upcoming`), plus `optional` for a file-less track that is
/// not wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = TrackState)]
pub enum TrackStateView {
    /// The album's grab is in flight and the track has no file yet.
    Downloading,
    /// A wanted track with no file.
    Missing,
    /// A file-less track off the album's standard edition that is not wanted:
    /// it never makes the album missing and is never searched for.
    Optional,
    /// At least one imported file backs the track.
    Available,
}

impl From<TrackState> for TrackStateView {
    fn from(state: TrackState) -> Self {
        match state {
            TrackState::Downloading => Self::Downloading,
            TrackState::Missing => Self::Missing,
            TrackState::Optional => Self::Optional,
            TrackState::Available => Self::Available,
        }
    }
}

/// The standing of a track that is not on its album's standard edition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = EditionExtra)]
pub enum EditionExtraView {
    /// Not wanted: never makes the album missing, never searched for.
    Optional,
    /// Wanted again because the operator asked for it.
    Wanted,
}

impl From<EditionExtra> for EditionExtraView {
    fn from(extra: EditionExtra) -> Self {
        match extra {
            EditionExtra::Optional => Self::Optional,
            EditionExtra::Wanted => Self::Wanted,
        }
    }
}

/// Read view of one imported track file on an album's per-file surface.
///
/// The row the file-delete UI addresses, carrying its owning track's number and
/// title so a file lists under the right track without a second lookup.
#[derive(Debug, serde::Serialize, ToSchema)]
pub struct TrackFileView {
    /// Surrogate primary key.
    pub id: i64,
    /// The track this file backs.
    pub track_id: i64,
    /// Track number within its disc.
    pub track_number: u16,
    /// Owning track's title.
    pub track_title: String,
    /// Absolute path of the imported file.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// The quality tier's storage-contract string, when the import classified
    /// one; `null` otherwise.
    pub quality: Option<String>,
    /// When the file was imported (RFC3339).
    pub imported_at: String,
}

impl TrackFileView {
    /// Project a [`TrackFile`] carrying its owning [`Track`]'s number and title.
    pub(crate) fn new(file: TrackFile, track: &Track) -> Self {
        Self {
            id: file.id,
            track_id: file.track_id,
            track_number: track.track_number,
            track_title: track.title.clone(),
            path: file.path,
            size_bytes: file.size_bytes,
            quality: file.quality.map(|tier| tier.as_str().to_owned()),
            imported_at: rfc3339::print(file.imported_at),
        }
    }
}

/// Read view of the files backing an album — one roll-up, not per-file rows.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TrackFileAggregateView {
    /// Total imported files across the album's tracks.
    pub track_file_count: u32,
    /// The dominant quality tier's storage-contract string, when any file is
    /// classified — the frontend maps it to a display label.
    pub quality: Option<String>,
    /// The most recent import time (RFC3339), when any file exists.
    pub latest_imported_at: Option<String>,
    /// Summed size of the album's files, in bytes.
    pub total_size_bytes: u64,
}

impl From<AlbumFileAggregate> for TrackFileAggregateView {
    fn from(aggregate: AlbumFileAggregate) -> Self {
        Self {
            track_file_count: aggregate.track_file_count,
            quality: aggregate
                .dominant_quality
                .map(|tier| tier.as_str().to_owned()),
            latest_imported_at: aggregate.latest_imported_at.map(rfc3339::print),
            total_size_bytes: aggregate.total_size_bytes,
        }
    }
}

/// Full album-detail view: the album, its owning artist, its tracks, the file
/// roll-up, and its History.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AlbumDetailView {
    /// The album (carrying its have/total track facets).
    pub album: AlbumView,
    /// The owning artist's id.
    pub artist_id: i64,
    /// The owning artist's display name.
    pub artist_name: String,
    /// The album's tracks, disc then track order.
    pub tracks: Vec<TrackView>,
    /// The roll-up of every file backing the album.
    pub files: TrackFileAggregateView,
    /// The album's newest History lines, newest first.
    pub history: Vec<HistoryLineView>,
}

impl AlbumDetailView {
    /// Assemble the album-detail view, computing the album's [`LibraryStateView`]
    /// and each track's own-row state from the album's in-flight-grab flag
    /// (`album_is_downloading`) and the track file join. The album
    /// carries its entries in `album_notes`.
    pub(crate) fn assemble(
        detail: AlbumDetail,
        album_is_downloading: bool,
        album_notes: &AlbumNotes,
        now: Timestamp,
    ) -> Self {
        let AlbumDetail {
            album,
            facets,
            artist_id,
            artist_name,
            tracks,
            tracks_with_files,
            edition_extras,
            files,
            history,
        } = detail;
        let album_state = album_library_state(&album, facets, album_is_downloading, now);
        let track_views = tracks
            .into_iter()
            .map(|track| {
                let has_file = tracks_with_files.contains(&track.id);
                let edition_extra = edition_extras.get(&track.id).copied();
                TrackView {
                    id: track.id,
                    number: track.track_number,
                    disc_number: track.disc_number,
                    has_file,
                    duration_ms: track.duration_ms,
                    state: track_state(has_file, edition_extra, album_is_downloading).into(),
                    edition_extra: edition_extra.map(EditionExtraView::from),
                    title: track.title,
                }
            })
            .collect();
        Self {
            album: AlbumView::with_facets(
                album,
                facets.total,
                facets.have,
                album_state.into(),
                album_notes,
            ),
            artist_id,
            artist_name,
            tracks: track_views,
            files: TrackFileAggregateView::from(files),
            history: history.into_iter().map(HistoryLineView::from).collect(),
        }
    }
}

/// Result of getting an artist's studio albums.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct StudioAlbumsView {
    /// Albums the request monitored.
    pub albums: u64,
}

/// Result of an album rescan: the reconcile counts.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AlbumRescanView {
    /// Track-file rows pruned because their on-disk file was gone.
    pub pruned: u32,
    /// Track-file rows added for matched files, where they lie or moved into
    /// the album's folder, a better copy replacing a file included.
    pub added: u32,
    /// On-disk audio files ignored: they matched no track in this album, their
    /// track already holds a file with other content or another file claims it
    /// as strongly with other content, or their path is not UTF-8.
    pub ignored: u32,
    /// Files deleted from disk: copies of a file a track keeps, and recorded
    /// files a better copy replaced.
    pub removed: u32,
}

impl From<AlbumRescanSummary> for AlbumRescanView {
    fn from(summary: AlbumRescanSummary) -> Self {
        Self {
            pruned: summary.pruned,
            added: summary.added,
            ignored: summary.ignored,
            removed: summary.removed,
        }
    }
}

/// Read view of an artist metadata search candidate (MusicBrainz).
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ArtistCandidateView {
    /// MusicBrainz id (the add key).
    pub mb_id: String,
    /// Display name.
    pub name: String,
    /// Sort name, when the provider supplies one.
    pub sort_name: Option<String>,
    /// Disambiguation comment, when present.
    pub disambiguation: Option<String>,
    /// ISO 3166-1 alpha-2 country code, when known.
    pub country: Option<String>,
    /// The library's artist of this MusicBrainz id; `null` when it has none.
    #[schema(required = true)]
    pub library: Option<LibraryRefView>,
}

impl ArtistCandidateView {
    pub(crate) fn new(
        candidate: ArtistMetadataSearchResult,
        library: Option<LibraryRefView>,
    ) -> Self {
        Self {
            mb_id: candidate.mb_id.as_str().to_owned(),
            name: candidate.name,
            sort_name: candidate.sort_name,
            disambiguation: candidate.disambiguation,
            country: candidate.country,
            library,
        }
    }
}

/// Read view of an album (release-group) metadata search candidate.
///
/// The add flow is artist-centric: picking an album adds its parent artist via
/// `artist_mb_id`. A candidate with no `artist_mb_id` (a rare creditless row)
/// is shown but cannot be added.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct AlbumCandidateView {
    /// MusicBrainz release-group id.
    pub mb_id: String,
    /// Display title.
    pub title: String,
    /// Release kind (`Album`, `Ep`, `Single`, `Compilation`, `Live`,
    /// `Soundtrack`, `Other`).
    pub release_type: String,
    /// First-release year, when known.
    pub year: Option<u16>,
    /// MusicBrainz id of the first credited artist (the add key), when present.
    pub artist_mb_id: Option<String>,
    /// Display name of the first credited artist, when present.
    pub artist_name: Option<String>,
    /// Cover Art Archive front-cover URL, derived from `mb_id`.
    pub cover_art_url: String,
    /// The library's album of this release group, when it is monitored or on
    /// disk; `null` when the library has none or only lists it.
    #[schema(required = true)]
    pub library: Option<LibraryRefView>,
    /// The library's artist to add the album to: the one that has the album
    /// already, else the first credited artist the library has; `null` when it
    /// has none.
    #[schema(required = true)]
    pub artist_id: Option<i64>,
}

impl AlbumCandidateView {
    pub(crate) fn new(candidate: AlbumMetadataSearchResult, standing: AlbumStanding) -> Self {
        Self {
            library: standing.library,
            artist_id: standing.artist_id,
            cover_art_url: cider_core::release_group_cover_art_url(&candidate.mb_id),
            mb_id: candidate.mb_id.as_str().to_owned(),
            title: candidate.title,
            release_type: release_type_str(candidate.release_type),
            year: candidate.year,
            artist_mb_id: candidate
                .credit
                .as_ref()
                .map(|credit| credit.first().mb_id.as_str().to_owned()),
            artist_name: candidate
                .credit
                .as_ref()
                .map(|credit| credit.first().name.clone()),
        }
    }
}

/// Read view of a metadata profile.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MetadataProfileView {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen display name.
    pub name: String,
    /// Profile kind (`Standard`, `None`, `Compilations`, `AlbumsOnly`).
    pub kind: String,
    /// The release types this profile monitors.
    pub allowed_release_types: Vec<String>,
    /// Whether this is a seeded profile or the default, which cannot be
    /// deleted and whose kind is fixed; its name and release types may be
    /// edited.
    pub seeded: bool,
    /// Whether an add takes this profile when none is chosen; exactly one
    /// profile is the default.
    pub is_default: bool,
    /// Creation time (RFC3339).
    pub created_at: String,
}

impl From<MetadataProfile> for MetadataProfileView {
    fn from(profile: MetadataProfile) -> Self {
        Self {
            seeded: super::handlers::is_seeded_profile(&profile),
            is_default: profile.is_default,
            id: profile.id,
            name: profile.name,
            kind: profile.kind.as_str().to_owned(),
            allowed_release_types: profile
                .allowed_release_types
                .into_iter()
                .map(release_type_str)
                .collect(),
            created_at: rfc3339::print(profile.created_at),
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use std::collections::{HashMap, HashSet};

    use super::{
        AlbumNotes, AlbumView, ArtistDetailView, ArtistView, MetadataProfileView, MissingAlbumView,
        TrackFileView,
    };
    use crate::library_state::LibraryStateView;
    use crate::music_routes::port::ArtistDetail;
    use cider_core::{
        Album, Artist, MbId, MetadataProfile, MetadataProfileKind, QualityTier, ReleaseType, Track,
        TrackFile,
    };
    use cider_storage::test_util::at;
    use cider_storage::{AlbumCounts, AlbumTrackFacets};

    #[test]
    fn artist_view_projects_newtypes_to_scalars() {
        let artist = Artist {
            id: 7,
            mb_id: Some(MbId::try_from("83d91898-7763-47d7-b03b-b92132375c47").expect("mbid")),
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: Some("GB".to_owned()),
            genres: vec!["progressive rock".to_owned()],
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 2,
            root_folder_id: 3,
            path: None,
            added_at: at(1_000),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        };
        let view = ArtistView::from(artist);
        assert_eq!(
            Some("83d91898-7763-47d7-b03b-b92132375c47".to_owned()),
            view.mb_id,
        );
        assert_eq!("1970-01-01T00:16:40+00:00", view.added_at);
        assert_eq!(0, view.album_count, "From defaults album counts to zero");
        assert_eq!(0, view.monitored_album_count);
    }

    #[test]
    fn artist_view_with_counts_carries_the_album_counts() {
        let artist = Artist {
            id: 7,
            mb_id: None,
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: Some("GB".to_owned()),
            genres: vec!["progressive rock".to_owned()],
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 2,
            root_folder_id: 3,
            path: None,
            added_at: at(1_000),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        };
        let counts = AlbumCounts {
            total: 5,
            monitored: 3,
            held: 2,
            complete: 1,
        };
        let view = ArtistView::with_counts(artist, counts, Vec::new(), LibraryStateView::Missing);
        assert_eq!(
            counts,
            AlbumCounts {
                total: view.album_count,
                monitored: view.monitored_album_count,
                held: view.held_album_count,
                complete: view.complete_album_count,
            },
        );
        assert_eq!(LibraryStateView::Missing, view.state);
    }

    #[test]
    fn album_view_projects_release_type_to_its_storage_string() {
        let album = Album {
            id: 9,
            artist_id: 7,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
            cover_art_url: None,
        };
        let view = AlbumView::from(album);
        assert_eq!("Album", view.release_type);
        assert!(!view.monitored);
        assert_eq!(0, view.track_count, "From defaults track facets to zero");
        assert_eq!(0, view.have_track_count);
        assert_eq!(
            (None, None),
            (view.auto_unmonitored_at, view.edition_judged_at),
            "From carries no notes",
        );
    }

    fn album(id: i64, title: &str) -> Album {
        Album {
            id,
            artist_id: 7,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            cover_art_url: None,
        }
    }

    #[test]
    fn album_view_with_facets_carries_the_track_counts() {
        let view = AlbumView::with_facets(
            album(9, "Animals"),
            10,
            4,
            LibraryStateView::Missing,
            &AlbumNotes::default(),
        );
        assert_eq!(10, view.track_count);
        assert_eq!(4, view.have_track_count);
        assert_eq!(LibraryStateView::Missing, view.state);
    }

    #[test]
    fn album_view_with_facets_carries_only_its_own_notes() {
        let notes = AlbumNotes {
            auto_unmonitored_at: HashMap::from([(9, at(3_000)), (10, at(4_000))]),
            edition_judged_at: HashMap::from([(9, at(1_000))]),
        };

        let views = [9, 11].map(|id| {
            let view = AlbumView::with_facets(
                album(id, "Animals"),
                1,
                1,
                LibraryStateView::Available,
                &notes,
            );
            (view.auto_unmonitored_at, view.edition_judged_at)
        });

        assert_eq!(
            [
                (
                    Some("1970-01-01T00:50:00+00:00".to_owned()),
                    Some("1970-01-01T00:16:40+00:00".to_owned()),
                ),
                (None, None),
            ],
            views,
            "an album reads its own entries as RFC3339 and an album without any reads null",
        );
    }

    #[test]
    fn album_view_surfaces_the_derived_cover_art_url() {
        let url = cider_core::release_group_cover_art_url(
            &MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid"),
        );
        let album = Album {
            cover_art_url: Some(url.clone()),
            ..album(9, "Animals")
        };
        let view = AlbumView::from(album);
        assert_eq!(Some(url), view.cover_art_url);
    }

    #[test]
    fn artist_detail_view_derives_track_total_and_complete_albums() {
        let artist = Artist {
            id: 7,
            mb_id: None,
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: Some("GB".to_owned()),
            genres: vec!["progressive rock".to_owned()],
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 2,
            root_folder_id: 3,
            path: None,
            added_at: at(1_000),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        };
        // Album 9 is complete (5/5), album 10 is partial (2/4), album 11 has no
        // facet entry (a track-less album) and must not count as complete.
        let album_facets = HashMap::from([
            (
                9,
                AlbumTrackFacets {
                    total: 5,
                    have: 5,
                    missing: 0,
                },
            ),
            (
                10,
                AlbumTrackFacets {
                    total: 4,
                    have: 2,
                    missing: 2,
                },
            ),
        ]);
        let detail = ArtistDetail {
            artist,
            albums: vec![
                album(9, "Animals"),
                album(10, "The Wall"),
                album(11, "Demos"),
            ],
            history: vec![],
            album_facets,
            studio_albums_lacking: 0,
        };
        let view = ArtistDetailView::assemble(
            detail,
            &HashSet::new(),
            &AlbumNotes::default(),
            Vec::new(),
            at(2_000),
        );
        assert_eq!(
            vec![MissingAlbumView {
                id: 10,
                title: "The Wall".to_owned(),
                missing_tracks: 2,
            }],
            view.artist.missing_albums,
        );
        assert_eq!(Some("GB".to_owned()), view.country);
        assert_eq!(vec!["progressive rock".to_owned()], view.genres);
        assert_eq!(9, view.track_total, "5 + 4 + 0");
        assert_eq!(1, view.complete_album_count, "only album 9 is complete");
        assert_eq!(5, view.albums[0].track_count);
        assert_eq!(5, view.albums[0].have_track_count);
        assert_eq!(
            0, view.albums[2].track_count,
            "track-less album defaults to 0"
        );
    }

    #[test]
    fn track_file_view_projects_track_fields_and_quality() {
        let track = Track {
            id: 3,
            album_id: 9,
            mb_id: None,
            disc_number: 1,
            track_number: 4,
            title: "Pigs on the Wing".to_owned(),
            duration_ms: Some(85_000),
        };
        let file = TrackFile {
            id: 42,
            track_id: 3,
            path: "/data/music/animals/04.flac".to_owned(),
            size_bytes: 27_000_000,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(1_000),
            grab_id: None,
        };
        let view = TrackFileView::new(file, &track);
        assert_eq!(42, view.id);
        assert_eq!(3, view.track_id);
        assert_eq!(4, view.track_number);
        assert_eq!("Pigs on the Wing", view.track_title);
        assert_eq!("/data/music/animals/04.flac", view.path);
        assert_eq!(27_000_000, view.size_bytes);
        assert_eq!(Some("Flac".to_owned()), view.quality);
        assert_eq!("1970-01-01T00:16:40+00:00", view.imported_at);
    }

    #[test]
    fn track_file_view_leaves_unclassified_quality_none() {
        let track = Track {
            id: 1,
            album_id: 1,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Untagged".to_owned(),
            duration_ms: None,
        };
        let file = TrackFile {
            id: 1,
            track_id: 1,
            path: "/data/music/x/01.mp3".to_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(0),
            grab_id: None,
        };
        assert_eq!(None, TrackFileView::new(file, &track).quality);
    }

    #[test]
    fn metadata_profile_view_flags_seeded_ids() {
        let seeded = MetadataProfile {
            id: 1,
            name: "Standard".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album, ReleaseType::Ep],
            is_default: false,
            created_at: at(0),
        };
        let view = MetadataProfileView::from(seeded);
        assert!(view.seeded, "id 1 is a seeded profile");
        assert_eq!(
            vec!["Album".to_owned(), "Ep".to_owned()],
            view.allowed_release_types
        );

        let custom = MetadataProfile {
            id: 99,
            name: "Custom".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![],
            is_default: false,
            created_at: at(0),
        };
        assert!(!MetadataProfileView::from(custom).seeded, "id 99 is custom");
    }
}
