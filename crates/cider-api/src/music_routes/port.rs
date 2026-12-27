//! The [`ArtistLibrary`] port — the object-safe seam the music routes drive.
//!
//! The artist routes need the music-library orchestration, but that
//! orchestration borrows collaborators from the adapter crates the API may not
//! name (`cider-metadata`, `cider-download`) by the `xtask deps:check` allowlist.
//!
//! So the API depends on this trait, not on a concrete service.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{
    Album, AlbumGenres, AlbumMetadataSearchResult, Artist, ArtistMetadataSearchResult,
    EditionExtra, MbId, Track, TrackHistory,
};
use cider_import::music::{DownloadFile, FileMapping, MappedFile};
use cider_import::{AlbumRescanSummary, ImportError};
use cider_search::{GrabRelease, ReleaseOrigin, ReleaseSearchView};
use cider_storage::{AlbumCounts, AlbumFileAggregate, AlbumTrackFacets, HistoryLine};

/// A validated request to add an artist under a library placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddArtist {
    /// MusicBrainz id (artist MBID) to resolve and persist.
    pub mb_id: MbId,
    /// Root folder the artist's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Metadata profile whose `allowed_release_types` drives which albums start
    /// monitored while no release group is picked.
    pub metadata_profile_id: i64,
    /// Whether the artist itself starts in the search loop.
    pub monitored: bool,
    /// The release group of the artist the operator picked: the only one
    /// monitored, whatever the metadata profile allows, unless the add monitors
    /// nothing.
    pub release_group: Option<MbId>,
}

/// A partial update to an artist's editable placement.
///
/// A `None` field is left unchanged (PATCH semantics). Identity (`mb_id`) /
/// metadata / file-derived state is not editable here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistPatch {
    /// New monitored flag, or `None` to leave unchanged.
    pub monitored: Option<bool>,
    /// New metadata profile, or `None` to leave unchanged. Must reference an
    /// existing profile (validated by the orchestration).
    pub metadata_profile_id: Option<i64>,
    /// New quality profile, or `None` to leave unchanged. Must reference an
    /// existing music-type profile (validated by the orchestration).
    pub quality_profile_id: Option<i64>,
    /// New root folder, or `None` to leave unchanged. Must reference an existing
    /// music-type root folder (validated by the orchestration).
    pub root_folder_id: Option<i64>,
}

/// The full detail of one tracked artist: the artist, its discography (albums),
/// and its newest History lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistDetail {
    /// The tracked artist.
    pub artist: Artist,
    /// The artist's albums (discography), title order.
    pub albums: Vec<Album>,
    /// The artist's newest History lines, newest first.
    pub history: Vec<HistoryLine>,
    /// Track facets of the whole discography, keyed by album id. An album with
    /// no tracks has no entry.
    pub album_facets: HashMap<i64, AlbumTrackFacets>,
    /// How many studio albums (type `Album`) the artist's discography lists that are not monitored
    /// and lack a tracklist or a wanted track's file.
    pub studio_albums_lacking: u64,
}

/// The full detail of one album: the album with its owning artist, its tracks
/// (each flagged for a backing file), a roll-up of the files backing it, and its
/// newest History lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumDetail {
    /// The album.
    pub album: Album,
    pub facets: AlbumTrackFacets,
    /// The owning artist's id.
    pub artist_id: i64,
    /// The owning artist's display name.
    pub artist_name: String,
    /// The genres picked for the album; `None` when it has none.
    pub genres: Option<AlbumGenres>,
    /// The album's tracks, disc then track order.
    pub tracks: Vec<Track>,
    /// The ids of tracks with at least one imported file — the per-track
    /// have/missing flag the view reads.
    pub tracks_with_files: HashSet<i64>,
    /// The standing of each track that is not on the album's standard edition,
    /// keyed by track id; a track on it has no entry.
    pub edition_extras: HashMap<i64, EditionExtra>,
    /// The roll-up of every file backing the album's tracks (count, size,
    /// newest import, dominant quality) for the Files card.
    pub files: AlbumFileAggregate,
    /// The album's newest History lines, newest first.
    pub history: Vec<HistoryLine>,
}

/// What a refresh did with one album.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlbumRefresh {
    /// What the rescan of its folders counted.
    pub rescan: AlbumRescanSummary,
    /// Its songs a tidy-up gave another folder or name.
    pub tidied: usize,
}

/// A completed download of an album that a manual import can read: one an
/// album grab brought and its download client still lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualImportDownload {
    /// The grab that brought the download, which names it to the manual
    /// import.
    pub grab_id: i64,
    /// The release title the grab recorded.
    pub release_title: String,
    /// The download client's display name.
    pub client: String,
    /// When the release was grabbed, Unix seconds.
    pub grabbed_at: i64,
    /// Its audio files, as the file listing shows them.
    pub file_count: usize,
    /// Their total size in bytes.
    pub size_bytes: u64,
}

/// What [`ArtistLibrary::set_track_wanted`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackWantOutcome {
    /// The track now stands as asked (or already did).
    Set,
    /// The track is on the album's standard edition, so it cannot be optional.
    OnStandardEdition,
    /// The artist's album holds no such track.
    NotFound,
}

/// What [`ArtistLibrary::add_to_artist`] did with the release group it named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumAddition {
    /// A new album of the artist, monitored.
    Added(Album),
    /// The artist's album already holding the release group, now monitored.
    Monitored(Album),
}

/// The artist-library operations the REST surface drives.
#[async_trait]
pub trait ArtistLibrary: Send + Sync {
    /// Search the music-metadata provider (MusicBrainz) for artists matching
    /// `query`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure.
    async fn lookup(&self, query: &str) -> Result<Vec<ArtistMetadataSearchResult>, ImportError>;

    /// Search the music-metadata provider (MusicBrainz) for release groups
    /// (albums / EPs / compilations) matching `query`, each carrying the
    /// artist-credit the add flow resolves the parent artist from.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure.
    async fn lookup_albums(
        &self,
        query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, ImportError>;

    /// Add an artist from a MusicBrainz id under the requested placement, with
    /// its discography: the picked release group monitored alone, or, with none
    /// picked, the types the metadata profile allows. Fires no backlog search.
    ///
    /// # Errors
    /// [`ImportError::ReleaseGroupHeldByAnotherArtist`] when another artist's album holds the
    /// picked release group, or [`ImportError`] on a provider, validation, or persistence failure;
    /// nothing is added then.
    async fn add(&self, request: &AddArtist, now: Timestamp) -> Result<Artist, ImportError>;

    /// Add release group `release_group` to artist `artist_id` as a monitored album, or monitor
    /// the artist's album already holding it; `None` when no artist has `artist_id`.
    ///
    /// # Errors
    /// [`ImportError::ReleaseGroupHeldByAnotherArtist`] when another artist's album holds it,
    /// [`ImportError::ReleaseGroupNotListed`] when MusicBrainz does not credit the artist with it,
    /// or [`ImportError`] on a provider or persistence failure.
    async fn add_to_artist(
        &self,
        artist_id: i64,
        release_group: &MbId,
    ) -> Result<Option<AlbumAddition>, ImportError>;

    /// Monitor every studio album (type `Album`) artist `id`'s discography lists that is not
    /// monitored and lacks a tracklist or a wanted track's file, whatever its metadata profile
    /// allows, provided there are exactly `named` of them; the number monitored, or `None` when no
    /// artist has `id`.
    ///
    /// # Errors
    /// [`ImportError::StudioAlbumsChanged`] when there is another number of them, with nothing
    /// monitored, or [`ImportError`] on a persistence failure.
    async fn monitor_studio_albums(&self, id: i64, named: u64) -> Result<Option<u64>, ImportError>;

    /// List tracked artists matching `filter`, sort-name then id.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn list(&self, filter: &ArtistListFilter) -> Result<Vec<Artist>, ImportError>;

    /// Album counts for `ids`, keyed by artist id. An artist with no albums
    /// (or one absent from the library) has no entry.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn album_counts(&self, ids: &[i64]) -> Result<HashMap<i64, AlbumCounts>, ImportError>;

    /// A representative album-cover URL per artist (its newest covered album),
    /// for artists whose portrait enrichment resolved nothing. Artists with no covered album
    /// have no entry.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn album_cover_fallbacks(&self, ids: &[i64])
    -> Result<HashMap<i64, String>, ImportError>;

    /// Fetch one artist's full detail (discography + History lines), or `None`
    /// when no artist has `id`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn detail(&self, id: i64) -> Result<Option<ArtistDetail>, ImportError>;

    /// Fetch one album's full detail (tracks + file roll-up + History lines,
    /// with the owning artist resolved from the album's `artist_id`), or `None`
    /// when no album has `album_id`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn album_detail(&self, album_id: i64) -> Result<Option<AlbumDetail>, ImportError>;

    /// Apply a partial update to an artist's editable placement, `None` when no
    /// artist has `id`. A `None` field in the patch is left unchanged.
    ///
    /// # Errors
    /// Returns [`ImportError::InvalidReference`] when the patch names a root
    /// folder / quality profile / metadata profile that is absent or of the
    /// wrong media type, or [`ImportError`] on a persistence failure.
    async fn update(&self, id: i64, patch: &ArtistPatch) -> Result<Option<Artist>, ImportError>;

    /// Delete an artist and its albums, tracks, files and history; with
    /// `delete_from_disk` its files go first, with each folder they leave empty
    /// up to the artist folder, only when every one lies in a music root folder.
    ///
    /// # Errors
    /// Returns [`ImportError::ArtistNotFound`] when absent, [`ImportError::File`]
    /// when a file lies outside them or cannot be removed (the rows are kept), or
    /// [`ImportError`] on a persistence failure.
    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError>;

    /// Delete one album and its tracks, files and history, leaving its artist;
    /// with `delete_files` its files go first, with each folder they leave empty
    /// up to the album folder, only when every one lies in a music root folder.
    ///
    /// # Errors
    /// Returns [`ImportError::AlbumNotFound`] when no album has `album_id`,
    /// [`ImportError::File`] when a file lies outside them or cannot be removed
    /// (the rows are kept), or [`ImportError`] on a persistence failure.
    async fn delete_album(&self, album_id: i64, delete_files: bool) -> Result<(), ImportError>;

    /// Reconcile one album's track files against its on-disk folders (prune
    /// vanished, add tag-matched, settle copies, ignore unmatched), then, while
    /// the music folders are to be tidied up, give it the folder and names of a
    /// new download. Contacts no metadata provider.
    ///
    /// # Errors
    /// Returns [`ImportError::AlbumNotFound`] when absent,
    /// [`ImportError::AlbumFolderMissing`] when no album folder is readable
    /// (nothing is pruned), or [`ImportError`] on a persistence failure.
    async fn refresh_album(&self, album_id: i64) -> Result<AlbumRefresh, ImportError>;

    /// Set an album's monitored flag, returning the updated album, or `None`
    /// when the artist / album is absent (an album whose `artist_id` does not
    /// match `artist_id` is a clean not-found, not a cross-artist toggle).
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn set_album_monitored(
        &self,
        artist_id: i64,
        album_id: i64,
        monitored: bool,
    ) -> Result<Option<Album>, ImportError>;

    /// Want track `track_id` of album `album_id` again, or leave it optional,
    /// when it is not on the album's standard edition (`wanted`). A track on the
    /// standard edition is always wanted.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn set_track_wanted(
        &self,
        artist_id: i64,
        album_id: i64,
        track_id: i64,
        wanted: bool,
    ) -> Result<TrackWantOutcome, ImportError>;

    /// Run a manual search for one album, returning ranked releases (best first)
    /// and the indexers that failed or timed out. Does not grab.
    ///
    /// # Errors
    /// Returns [`ImportError::AlbumNotFound`] when the album is absent (or its
    /// `artist_id` does not match), or [`ImportError`] on a search failure.
    async fn search_album(
        &self,
        artist_id: i64,
        album_id: i64,
    ) -> Result<ReleaseSearchView, ImportError>;

    /// Run a manual search across an artist's monitored albums, returning the
    /// combined ranked releases (best first), deduped by release id, and the
    /// indexers that failed or timed out. Does not grab.
    ///
    /// # Errors
    /// Returns [`ImportError::ArtistNotFound`] when the artist is absent, or
    /// [`ImportError`] on a search failure.
    async fn search_artist(&self, artist_id: i64) -> Result<ReleaseSearchView, ImportError>;

    /// Grab a chosen release for one album, only the album's files of one the
    /// pack fallback chose. Returns the client-side handle, or `None` when the
    /// artist has no such album.
    ///
    /// # Errors
    /// [`ImportError::NoDownloadClient`] when none is enabled,
    /// [`ImportError::Download`] when the client rejects the push, or
    /// [`ImportError`] on a persistence failure.
    async fn grab_album(
        &self,
        artist_id: i64,
        album_id: i64,
        release: &GrabRelease,
        origin: ReleaseOrigin,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError>;

    /// The completed downloads of album `album_id` a manual import can read,
    /// newest grab first: each download an album grab brought that its
    /// enabled download client still lists.
    ///
    /// # Errors
    /// Returns [`ImportError::AlbumNotFound`] when absent, or [`ImportError`]
    /// on a persistence or client failure.
    async fn manual_import_downloads(
        &self,
        album_id: i64,
    ) -> Result<Vec<ManualImportDownload>, ImportError>;

    /// The audio files of the download grab `grab_id` of album `album_id`
    /// brought, each with the track the matcher would land it on or why it
    /// would land it nowhere.
    ///
    /// # Errors
    /// Returns [`ImportError::AlbumNotFound`] when the album is absent,
    /// [`ImportError::DownloadItemNotFound`] when no grab of the album has
    /// `grab_id` or its client no longer lists the download,
    /// [`ImportError::DownloadRefused`] when the download has not finished or
    /// is not confined to its client's directory, or [`ImportError`] on any
    /// other failure.
    async fn manual_import_files(
        &self,
        album_id: i64,
        grab_id: i64,
    ) -> Result<Vec<DownloadFile>, ImportError>;

    /// Import the files of grab `grab_id`'s download that `mappings` map onto
    /// tracks of album `album_id`, then settle the grab as imported when any
    /// landed. The music import loop leaves the download alone meanwhile.
    ///
    /// # Errors
    /// As [`Self::manual_import_files`], plus
    /// [`ImportError::InvalidReference`] for a mapping that names no track of
    /// the album or names a file or track twice, and
    /// [`ImportError::DownloadFilesChanged`] when a mapped file is not the one
    /// listed.
    async fn manual_import(
        &self,
        album_id: i64,
        grab_id: i64,
        mappings: &[FileMapping],
        now: Timestamp,
    ) -> Result<Vec<MappedFile>, ImportError>;

    /// Read an artist's track history, newest first.
    ///
    /// # Errors
    /// Returns [`ImportError::ArtistNotFound`] when absent, or [`ImportError`]
    /// on a persistence failure.
    async fn history(&self, artist_id: i64) -> Result<Vec<TrackHistory>, ImportError>;

    /// Fill the tracklists of artist `id`'s albums that list none yet from the
    /// metadata provider, stamping each album filled with `now`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn fill_tracklists(&self, id: i64, now: Timestamp) -> Result<(), ImportError>;

    /// Auto-grab every monitored, file-less album of artist `id` right now.
    /// Returns the run tally, or `None` when no artist has `id`. It grabs; it does
    /// not return a ranked picker.
    ///
    /// # Errors
    /// [`ImportError`] on a persistence failure; a failed search or grab counts
    /// as `errored` instead.
    async fn search_missing(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError>;

    /// Auto-grab album `album_id`'s missing tracks right now, returning the run
    /// tally, or `None` when no album has `album_id`.
    ///
    /// # Errors
    /// [`ImportError`] on a persistence failure; a failed search or grab counts
    /// as `errored` instead.
    async fn search_album_missing(
        &self,
        album_id: i64,
        now: Timestamp,
    ) -> Result<Option<crate::search_missing::SearchMissingSummary>, ImportError>;
}

/// The `GET /api/artists` list filter.
///
/// Every field absent matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistListFilter {
    /// Restrict to monitored (`true`) / unmonitored (`false`) artists.
    pub monitored: Option<bool>,
    /// Restrict to a single metadata profile id.
    pub metadata_profile_id: Option<i64>,
    /// Restrict to a single root folder id.
    pub root_folder_id: Option<i64>,
    /// Substring the artist name must contain, matched case-insensitively
    /// (ASCII-and-Unicode via `to_lowercase`), mirroring the movies/series LIKE.
    pub name_contains: Option<String>,
}

impl ArtistListFilter {
    /// Whether `artist` passes every set predicate.
    #[must_use]
    pub fn matches(&self, artist: &Artist) -> bool {
        self.monitored.is_none_or(|m| artist.monitored == m)
            && self
                .metadata_profile_id
                .is_none_or(|id| artist.metadata_profile_id == id)
            && self
                .root_folder_id
                .is_none_or(|id| artist.root_folder_id == id)
            && self
                .name_contains
                .as_ref()
                .is_none_or(|q| artist.name.to_lowercase().contains(&q.to_lowercase()))
    }
}

#[cfg(test)]
mod filter_tests {
    use super::{Artist, ArtistListFilter};
    use jiff::Timestamp;

    fn artist_named(name: &str) -> Artist {
        Artist {
            id: 1,
            mb_id: None,
            name: name.to_owned(),
            sort_name: name.to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: Timestamp::from_second(0).expect("timestamp"),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    fn name_filter(q: &str) -> ArtistListFilter {
        ArtistListFilter {
            name_contains: Some(q.to_owned()),
            ..ArtistListFilter::default()
        }
    }

    #[test]
    fn name_match_is_case_insensitive() {
        let artist = artist_named("Brock Berrigan");
        assert!(name_filter("brock").matches(&artist), "lowercase needle");
        assert!(name_filter("BERRIGAN").matches(&artist), "uppercase needle");
        assert!(name_filter("Brock").matches(&artist), "exact-case needle");
    }

    #[test]
    fn name_match_still_rejects_absent_substring() {
        let artist = artist_named("Brock Berrigan");
        assert!(!name_filter("mozart").matches(&artist));
    }
}
