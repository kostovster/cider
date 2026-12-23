//! The [`SeriesLibrary`] port — the object-safe seam the series routes drive.
//!
//! The series routes need the TV-library orchestration (metadata lookup →
//! storage, season/episode monitor toggles, scoped manual search), but that
//! orchestration borrows collaborators from the adapter crates the API may not
//! name (`cider-metadata`, `cider-download`) by the `xtask deps:check` allowlist
//! — the API layer sees orchestrators, storage, and events only.
//!
//! So the API depends on this trait, not on a concrete service.

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{
    Episode, EpisodeHistory, Season, Series, SeriesAlias, SeriesCandidate, TmdbId, TvdbId,
};
use cider_import::ImportError;
use cider_search::{GrabRelease, ReleaseSearchView};
use cider_storage::{AliasWrite, EpisodeWithFile, NextAiring, SeasonEpisodeCounts, SeriesFilter};

/// Which season(s) of a freshly-added series start monitored.
///
/// The default is [`Self::LatestOnly`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeasonMonitor {
    /// Monitor the latest season (the currently-airing one for a `Continuing`
    /// series, else the last season with any aired episode) and every season yet
    /// to start, those the series gains later included.
    #[default]
    LatestOnly,
    /// Monitor every season, those the series gains later included.
    All,
    /// Monitor no season, now or later.
    None,
}

/// Which provider id a [`SeriesLibrary::add`] resolves the series from.
///
/// A TVDB id is used directly; a TMDB id is resolved to its TVDB counterpart by
/// the add orchestration before fetching full metadata (which is TVDB-keyed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesSource {
    /// Add by TVDB id (the natural key, used directly).
    Tvdb(TvdbId),
    /// Add by TMDB id (resolved to TVDB by the orchestration first).
    Tmdb(TmdbId),
}

/// A validated request to add a series under a library placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddSeries {
    /// The provider id to resolve and persist.
    pub source: SeriesSource,
    /// Root folder the series' files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Whether the series itself starts in the search loop.
    pub monitored: bool,
    /// Which season(s) start monitored.
    pub season_monitor: SeasonMonitor,
}

/// A partial update to a series' monitoring and editable placement.
///
/// A `None` field is left unchanged (PATCH semantics). Identity / metadata /
/// file-derived state is not editable here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesPatch {
    /// New monitored flag of every season and episode, new seasons included, or
    /// `None` to leave unchanged.
    pub monitored: Option<bool>,
    /// Whether the seasons yet to start download, or `None` to leave unchanged.
    /// Applied after `monitored`.
    pub new_seasons: Option<bool>,
    /// New quality profile, or `None` to leave unchanged. Must reference an
    /// existing TV-type profile (validated by the orchestration).
    pub quality_profile_id: Option<i64>,
    /// New root folder, or `None` to leave unchanged. Must reference an existing
    /// TV-type root folder (validated by the orchestration).
    pub root_folder_id: Option<i64>,
}

/// The scope a manual search runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    /// Every monitored, file-less episode of the series.
    Series,
    /// Every monitored, file-less episode of one season (by season number).
    Season(u16),
    /// One episode (by episode id).
    Episode(i64),
}

/// The full detail of one tracked series: the series, its seasons paired with
/// per-season episode counts, and a recent slice of episode history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesDetail {
    /// The tracked series.
    pub series: Series,
    /// Whether the seasons it gains later arrive monitored, as stored; an ended
    /// series ignores it.
    pub monitors_new_seasons: bool,
    /// The series' seasons, each paired with its episode counts.
    pub seasons: Vec<SeasonWithCounts>,
    /// Recent episode history across the series, newest first.
    pub recent_history: Vec<EpisodeHistory>,
}

/// A tracked series paired with its series-wide episode counts.
///
/// A series with no episodes carries `0/0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesWithCounts {
    /// The tracked series.
    pub series: Series,
    /// Episodes with at least one attached file, across the regular seasons
    /// (specials excluded).
    pub downloaded_episodes: u32,
    /// Total episodes across the regular seasons (specials excluded).
    pub total_episodes: u32,
    /// Distinct regular seasons (specials excluded) that carry at least one
    /// episode.
    pub season_count: u32,
    /// The episode airing next across the series, `None` when no episode is yet
    /// to air — the list's "next airing" cell.
    pub next_airing: Option<NextAiring>,
    /// The first regular season that lists episodes and a date for none of them.
    pub announced_season: Option<u16>,
}

/// One season paired with its episode counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonWithCounts {
    pub season: Season,
    /// Total episodes in the season.
    pub total_episodes: u32,
    /// Episodes with at least one attached file.
    pub downloaded_episodes: u32,
}

impl SeasonWithCounts {
    /// Pair a season with the matching [`SeasonEpisodeCounts`] row, defaulting to
    /// zero counts when the season has no episodes (no count row).
    #[must_use]
    pub fn new(season: Season, counts: Option<SeasonEpisodeCounts>) -> Self {
        let (total_episodes, downloaded_episodes) =
            counts.map_or((0, 0), |c| (c.total, c.downloaded));
        Self {
            season,
            total_episodes,
            downloaded_episodes,
        }
    }
}

/// The outcome of a series metadata refresh: the refreshed series
/// paired with the counts of season / episode rows the refresh newly inserted.
///
/// `new_seasons` / `new_episodes` count only the rows the reconcile
/// *inserted*; an in-place update of an existing episode is not counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesRefresh {
    /// The series after its metadata columns were overwritten from the provider.
    pub series: Series,
    /// Seasons newly inserted by this refresh.
    pub new_seasons: usize,
    /// Episodes newly inserted by this refresh.
    pub new_episodes: usize,
}

/// The series-library operations the REST surface drives.
///
/// One object-safe trait the composition root implements on its owned TV
/// collaborators. The API holds the trait so it never names the adapter crates
/// the orchestration's collaborators live in.
#[async_trait]
pub trait SeriesLibrary: Send + Sync {
    /// Search the series-metadata provider (TMDB) for `query`, as add-candidate
    /// rows.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider failure.
    async fn lookup(
        &self,
        query: &str,
        year: Option<u16>,
    ) -> Result<Vec<SeriesCandidate>, ImportError>;

    /// Add a series from a TVDB / TMDB id under the requested placement,
    /// creating the series + season + episode rows and applying the
    /// season-monitor policy.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a provider, validation, or persistence
    /// failure.
    async fn add(&self, request: &AddSeries, now: Timestamp) -> Result<Series, ImportError>;

    /// List tracked series matching `filter`, title then id, each paired with its
    /// series-wide episode counts.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn list(&self, filter: &SeriesFilter) -> Result<Vec<SeriesWithCounts>, ImportError>;

    /// Fetch one series' full detail (seasons + counts + recent history), or
    /// `None` when no series has `id`.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn detail(&self, id: i64) -> Result<Option<SeriesDetail>, ImportError>;

    /// List every episode of `series_id`, each paired with whether a file is
    /// attached, ordered by season then episode number.
    ///
    /// # Errors
    /// Returns [`ImportError::SeriesNotFound`] when absent, or [`ImportError`]
    /// on a persistence failure.
    async fn episodes(&self, series_id: i64) -> Result<Vec<EpisodeWithFile>, ImportError>;

    /// Apply a partial update to a series, `None` when no series has `id`; a
    /// `None` field is left unchanged. Turning its new seasons on refreshes its
    /// metadata first, and changes nothing when that fails.
    ///
    /// # Errors
    /// [`ImportError::InvalidReference`] on an absent root folder or quality
    /// profile or one of the wrong media type, [`ImportError::Metadata`] on a
    /// failed refresh, or [`ImportError`] on a persistence failure.
    async fn update(&self, id: i64, patch: &SeriesPatch) -> Result<Option<Series>, ImportError>;

    /// Replace series `id`'s release names with `aliases`, in their order, unless
    /// the list is refused; `[]` clears them.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn set_aliases(
        &self,
        id: i64,
        aliases: &[SeriesAlias],
    ) -> Result<AliasWrite, ImportError>;

    /// Delete a series and its seasons / episodes / files / history (FKs
    /// cascade). With `delete_from_disk` the files no other series records are
    /// removed first, only when every one lies in a tv root folder.
    ///
    /// # Errors
    /// Returns [`ImportError::SeriesNotFound`] when absent, [`ImportError::File`]
    /// when a file lies outside them or cannot be removed (the rows are kept),
    /// or [`ImportError`] on a persistence failure.
    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError>;

    /// Set a season's monitored flag, cascading to that season's episodes.
    /// Returns the updated season.
    ///
    /// # Errors
    /// [`ImportError::SeasonNotFound`] when the series or the season is absent,
    /// or [`ImportError`] on a persistence failure.
    async fn set_season_monitored(
        &self,
        series_id: i64,
        season_number: u16,
        monitored: bool,
    ) -> Result<Season, ImportError>;

    /// Set an episode's monitored flag. Returns the updated episode, or `None`
    /// when the series / episode is absent.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn set_episode_monitored(
        &self,
        series_id: i64,
        episode_id: i64,
        monitored: bool,
    ) -> Result<Option<Episode>, ImportError>;

    /// Run a manual search at `scope`, returning the ranked releases (best
    /// first) merged across episodes in scope, and the indexers that failed or
    /// timed out. Does not grab — mirrors the movie manual-search endpoint.
    ///
    /// # Errors
    /// Returns [`ImportError::SeriesNotFound`] when the series is absent,
    /// [`ImportError`] on a search failure.
    async fn search(
        &self,
        series_id: i64,
        scope: SearchScope,
    ) -> Result<ReleaseSearchView, ImportError>;

    /// Grab the release the operator chose for series `series_id`, from the
    /// release list of its episode `episode_id` when one is given. Returns the
    /// download client's handle, `None` when the series is absent.
    ///
    /// # Errors
    /// [`ImportError::InvalidReference`] for an episode that is not of the
    /// series, [`ImportError::NoDownloadClient`] when no client is enabled,
    /// [`ImportError::Download`] when it rejects the push, or [`ImportError`] on
    /// a persistence failure.
    async fn grab(
        &self,
        series_id: i64,
        episode_id: Option<i64>,
        release: &GrabRelease,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError>;

    /// Read a series' complete episode history, newest first.
    ///
    /// # Errors
    /// Returns [`ImportError::SeriesNotFound`] when absent, or [`ImportError`]
    /// on a persistence failure.
    async fn history(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, ImportError>;

    /// Episodes that aired in `[start, end)`, paired with their series, ordered
    /// by air date; with `monitored_only`, only the monitored ones and those
    /// holding a file.
    ///
    /// # Errors
    /// Returns [`ImportError`] on a persistence failure.
    async fn calendar(
        &self,
        start: Timestamp,
        end: Timestamp,
        monitored_only: bool,
    ) -> Result<Vec<CalendarEntry>, ImportError>;

    /// Refresh series `id`'s metadata from its provider: overwrite the metadata
    /// columns (title / status / network / artwork / …), reconcile any new
    /// seasons and episodes into the library, stamp `metadata_refreshed_at`, and
    /// return the refreshed series with the counts of newly-inserted rows.
    /// Existing episodes are updated in place (surrogate ids and
    /// their file links survive); existing monitored flags are never touched.
    ///
    /// # Errors
    /// Returns [`ImportError::SeriesNotFound`] when no series has `id`,
    /// [`ImportError::Metadata`] on a provider failure, or [`ImportError`] on a
    /// persistence failure.
    async fn refresh_series(&self, id: i64, now: Timestamp) -> Result<SeriesRefresh, ImportError>;

    /// Auto-grab every monitored, file-less episode of series `id` right now.
    /// Returns the run tally, or `None` when no series has `id`. It grabs; it does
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
}

/// One calendar row: an episode paired with its owning series. The series
/// is carried so the calendar / iCal surface can render the series title without
/// a second lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEntry {
    /// The episode airing in the window.
    pub episode: Episode,
    /// The series the episode belongs to.
    pub series: Series,
    /// The number of the season the episode belongs to — the "SxxEyy" subtitle.
    pub season_number: u16,
    /// Whether at least one file is attached to the episode.
    pub has_file: bool,
    /// Total size in bytes of the files backing the episode, `None` when none are
    /// attached.
    pub size_bytes: Option<i64>,
    /// How many episodes its season lists, aired or not, monitored or not.
    pub season_episode_count: u32,
    /// When the automatic search last searched the episode; `None` when it never did.
    pub last_search_at: Option<Timestamp>,
}
