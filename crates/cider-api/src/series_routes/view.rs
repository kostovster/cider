//! Wire-format DTOs for the series routes.
//!
//! The cider-core domain records ([`Series`], [`Season`], [`Episode`],
//! [`EpisodeHistory`]) and the metadata transfer type [`SeriesCandidate`] carry
//! `Url`, `Timestamp`, and validated newtypes. These response *views*
//! project them onto plain wire types — URLs as strings, timestamps as RFC3339
//! strings, identifiers as their inner scalars — so the OpenAPI schema stays
//! simple and the wire shape is stable. None of these carries a secret.

use cider_common::rfc3339;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use std::collections::{HashMap, HashSet};

use cider_core::{
    Episode, EpisodeAiring, EpisodeFile, EpisodeHistory, NewSeasons, SPECIALS_SEASON_NUMBER,
    Season, Series, SeriesAlias, SeriesCandidate, SeriesStatus,
};
use cider_storage::{EpisodeRemoval, EpisodeWithFile, NextAiring, OwnedFiles};

use crate::library_ref::LibraryRefView;
use crate::library_state::LibraryStateView;
use crate::series_routes::port::{CalendarEntry, SeasonWithCounts, SeriesDetail, SeriesRefresh};

// Pinned here so the wire shape does not depend on the storage repo's private mapping.
fn status_str(status: SeriesStatus) -> String {
    match status {
        SeriesStatus::Continuing => "continuing",
        SeriesStatus::Ended => "ended",
        SeriesStatus::Upcoming => "upcoming",
    }
    .to_owned()
}

/// Read view of a tracked series.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesView {
    /// Surrogate primary key.
    pub id: i64,
    /// TVDB identifier (the natural key).
    pub tvdb_id: u32,
    /// TMDB identifier, when cross-referenced.
    pub tmdb_id: Option<u32>,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<String>,
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Broadcast lifecycle status (`continuing`, `ended`, `upcoming`).
    pub status: String,
    /// Synopsis, when present.
    pub overview: Option<String>,
    /// Originating network / broadcaster, when known.
    pub network: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// Backdrop artwork URL, when present.
    pub backdrop_url: Option<String>,
    /// Whether cider follows this series: a season or an episode of it is
    /// monitored, or it has not ended and its new seasons are.
    pub monitored: bool,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Root folder the series' files live under.
    pub root_folder_id: i64,
    /// Absolute path of the series' library folder, when laid down.
    pub path: Option<String>,
    /// Episodes with at least one attached file across the regular seasons
    /// (specials excluded).
    pub downloaded_episodes: u32,
    /// Total episodes across the regular seasons (specials excluded).
    pub total_episodes: u32,
    /// Distinct regular seasons (specials excluded) that carry at least one
    /// episode.
    pub season_count: u32,
    /// The monitored episodes whose `state` is `missing`: aired, with no file, and
    /// not downloading now.
    pub missing_episodes: u32,
    /// The episode airing next across the series; `null` when no episode is yet
    /// to air, and on the add, update, release-name and refresh responses.
    pub next_airing: Option<NextAiringView>,
    /// The first regular season listed with episodes and a date for none of
    /// them; `null` with none, for an ended series, and on the add, update,
    /// release-name and refresh responses.
    #[schema(required = true)]
    pub announced_season: Option<u16>,
    /// The extra release names the series is known by, in the order they were
    /// set.
    pub aliases: Vec<SeriesAliasView>,
    /// When the series was added (RFC3339).
    pub added_at: String,
    /// Last search-loop run (RFC3339), when ever.
    pub last_search_at: Option<String>,
    /// The unified library state: the worst of the series' monitored
    /// episodes' states under `downloading > missing > upcoming > available`.
    /// Distinct from `status` (the broadcast lifecycle) and `monitored`.
    pub state: LibraryStateView,
}

/// An extra release name of a series.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesAliasView {
    /// The whole title a release writes before its season marker.
    pub title: String,
    /// The year a release may write beside the title; `null` admits any year.
    #[schema(required = true)]
    pub year: Option<u16>,
}

impl From<&SeriesAlias> for SeriesAliasView {
    fn from(alias: &SeriesAlias) -> Self {
        Self {
            title: alias.title().to_owned(),
            year: alias.year(),
        }
    }
}

/// The episode of a series that airs next.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct NextAiringView {
    /// Its air date (RFC3339).
    pub at: String,
    /// Its season's number.
    pub season_number: u16,
    /// Its number within the season.
    pub episode_number: u16,
}

impl From<NextAiring> for NextAiringView {
    fn from(next: NextAiring) -> Self {
        Self {
            at: rfc3339::print(next.at),
            season_number: next.season_number,
            episode_number: next.episode_number,
        }
    }
}

/// A series' episode counts, as [`SeriesView`] carries them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SeriesCounts {
    pub downloaded_episodes: u32,
    pub total_episodes: u32,
    pub season_count: u32,
    pub missing_episodes: u32,
}

/// What a series' episodes say of what is to come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ToCome {
    /// The episode airing next.
    pub next_airing: Option<NextAiring>,
    /// The first regular season with episodes and a date for none.
    pub announced_season: Option<u16>,
}

impl SeriesView {
    /// Project a [`Series`] onto the wire view with explicit series-wide episode
    /// counts, what is to come of it and its computed [`LibraryStateView`]. The
    /// counts are supplied by the caller rather than read from the `Series`,
    /// which carries no file link.
    pub(crate) fn with_counts(
        series: Series,
        counts: SeriesCounts,
        to_come: ToCome,
        state: LibraryStateView,
    ) -> Self {
        let ended = matches!(series.status, SeriesStatus::Ended);
        Self {
            id: series.id,
            tvdb_id: series.tvdb_id.get(),
            tmdb_id: series.tmdb_id.map(cider_core::TmdbId::get),
            imdb_id: series.imdb_id.map(|id| id.as_str().to_owned()),
            title: series.title,
            original_title: series.original_title,
            year: series.year,
            status: status_str(series.status),
            overview: series.overview,
            network: series.network,
            poster_url: series.poster_url.map(|u| u.to_string()),
            backdrop_url: series.backdrop_url.map(|u| u.to_string()),
            monitored: series.monitored,
            quality_profile_id: series.quality_profile_id,
            root_folder_id: series.root_folder_id,
            path: series.path,
            downloaded_episodes: counts.downloaded_episodes,
            total_episodes: counts.total_episodes,
            season_count: counts.season_count,
            missing_episodes: counts.missing_episodes,
            next_airing: to_come.next_airing.map(NextAiringView::from),
            announced_season: to_come.announced_season.filter(|_| !ended),
            aliases: series.aliases.iter().map(SeriesAliasView::from).collect(),
            added_at: rfc3339::print(series.added_at),
            last_search_at: series.last_search_at.map(rfc3339::print),
            state,
        }
    }
}

impl From<Series> for SeriesView {
    /// Project a [`Series`] with zero episode counts and a neutral `available`
    /// state (a freshly-added
    /// series has no episodes, so its rollup is genuinely `available`).
    fn from(series: Series) -> Self {
        Self::with_counts(
            series,
            SeriesCounts::default(),
            ToCome::default(),
            LibraryStateView::Available,
        )
    }
}

/// Read view of one season.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeasonView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning series.
    pub series_id: i64,
    /// Season number (`0` for specials).
    pub number: u16,
    /// Whether the search loop includes this season.
    pub monitored: bool,
}

impl From<Season> for SeasonView {
    fn from(season: Season) -> Self {
        Self {
            id: season.id,
            series_id: season.series_id,
            number: season.number,
            monitored: season.monitored,
        }
    }
}

/// Read view of one season paired with its episode counts (series detail).
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeasonDetailView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning series.
    pub series_id: i64,
    /// Season number (`0` for specials).
    pub number: u16,
    /// Whether the search loop includes this season.
    pub monitored: bool,
    /// Whether the season is unmonitored because cider stopped watching it on
    /// its own, and every episode of it has a file meeting its series' quality
    /// profile's cutoff as it stands now.
    pub best_quality_reached: bool,
    /// Total episodes in the season.
    pub total_episodes: u32,
    /// Episodes with at least one attached file.
    pub downloaded_episodes: u32,
    /// The unified library state: the worst of the season's monitored
    /// episodes' states.
    pub state: LibraryStateView,
    /// Whether the season's next automatic search asks for the whole season as
    /// one pack, its missing episodes having found nothing in two automatic
    /// searches since the season's last grab.
    pub pack_fallback: bool,
}

impl SeasonDetailView {
    fn new(season: &SeasonWithCounts, reads: &SeasonReads) -> Self {
        let id = season.season.id;
        Self {
            id,
            series_id: season.season.series_id,
            number: season.season.number,
            monitored: season.season.monitored,
            best_quality_reached: reads.best_quality_reached.contains(&id),
            total_episodes: season.total_episodes,
            downloaded_episodes: season.downloaded_episodes,
            state: reads
                .states
                .get(&id)
                .copied()
                .unwrap_or(LibraryStateView::Available),
            pack_fallback: reads.pack_fallbacks.contains(&id),
        }
    }
}

/// Read view of one episode.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct EpisodeView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning series.
    pub series_id: i64,
    /// Owning season.
    pub season_id: i64,
    /// Episode number within its season.
    pub number: u16,
    /// Series-absolute episode number, when the provider tracks one.
    pub absolute_number: Option<u16>,
    /// Episode title, when present.
    pub title: Option<String>,
    /// First-aired timestamp (RFC3339), when known.
    pub aired_at: Option<String>,
    /// Whether the search loop includes this episode.
    pub monitored: bool,
    /// Whether the episode is unmonitored because cider stopped watching it on
    /// its own, and its best file meets its series' quality profile's cutoff as
    /// it stands now; `false` on the monitor-toggle response and in calendar
    /// entries, which do not read it.
    pub best_quality_reached: bool,
    /// Whether at least one file is attached to the episode (the "downloaded"
    /// marker the series-detail UI shows per episode).
    pub has_file: bool,
    /// Total size in bytes of the files backing the episode, when any are
    /// attached (the per-episode size the series-detail UI shows).
    pub size_bytes: Option<i64>,
    /// The quality tier of the newest file backing the episode; `null` when it
    /// has none or its quality is unknown, on the monitor-toggle response and in
    /// calendar entries, which do not read it.
    #[schema(required = true)]
    pub quality: Option<String>,
    /// The unified library state of this episode, own-row (computed
    /// ignoring its `monitored` flag): file → available; else an in-flight grab →
    /// downloading; else unaired → upcoming; else missing.
    pub state: LibraryStateView,
    /// The last removal of the episode's file, by hand, by cleanup or outside
    /// cider, while it holds none; `null` otherwise, on the monitor-toggle
    /// response and in calendar entries, which do not read it.
    #[schema(required = true)]
    pub removal: Option<EpisodeRemovalView>,
    /// Whether cider searches for a copy better than the episode's files: it is
    /// monitored and aired, its best file is below its profile's cutoff under a
    /// profile with upgrades on, and no open grab or failure backoff holds it.
    /// `false` on the monitor-toggle response and in calendar entries.
    pub seeks_better_copy: bool,
}

/// The removal of an episode's file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct EpisodeRemovalView {
    /// When the file was removed (RFC3339).
    pub at: String,
    /// The removed file's quality tier, when it was known.
    #[schema(required = true)]
    pub quality: Option<String>,
    /// Whether cleanup removed it after the episode was watched.
    pub after_watching: bool,
}

impl From<EpisodeRemoval> for EpisodeRemovalView {
    fn from(removal: EpisodeRemoval) -> Self {
        Self {
            at: rfc3339::print(removal.at),
            quality: removal.quality.map(|tier| tier.as_str().to_owned()),
            after_watching: removal.after_watching,
        }
    }
}

/// What the episode list reads of one episode beside its row and files.
#[derive(Debug, Default)]
pub(crate) struct EpisodeReads {
    /// Whether cider stopped watching it at its cutoff and that still holds.
    pub best_quality_reached: bool,
    /// The last removal of its file, while it holds none.
    pub removal: Option<EpisodeRemoval>,
    /// Whether cider searches for a better copy.
    pub seeks_better_copy: bool,
}

impl EpisodeView {
    /// Project an [`Episode`] onto the wire view with an explicit `has_file`
    /// flag, per-episode `size_bytes` and its computed [`LibraryStateView`]. All
    /// three are supplied by the caller rather than read from the `Episode`
    /// (which carries no file link) so the source of the signals is always
    /// visible at the call site.
    pub(crate) fn new(
        episode: Episode,
        has_file: bool,
        size_bytes: Option<i64>,
        state: LibraryStateView,
    ) -> Self {
        Self {
            id: episode.id,
            series_id: episode.series_id,
            season_id: episode.season_id,
            number: episode.number,
            absolute_number: episode.absolute_number,
            title: episode.title,
            aired_at: episode.aired_at.map(rfc3339::print),
            monitored: episode.monitored,
            best_quality_reached: false,
            has_file,
            size_bytes,
            quality: None,
            state,
            removal: None,
            seeks_better_copy: false,
        }
    }

    /// Project an [`EpisodeWithFile`] with its computed [`LibraryStateView`]
    /// and its reads.
    pub(crate) fn from_with_file(
        row: EpisodeWithFile,
        state: LibraryStateView,
        reads: EpisodeReads,
    ) -> Self {
        Self {
            best_quality_reached: reads.best_quality_reached,
            quality: row.quality.map(|tier| tier.as_str().to_owned()),
            removal: reads.removal.map(EpisodeRemovalView::from),
            seeks_better_copy: reads.seeks_better_copy,
            ..Self::new(row.episode, row.has_file, row.size_bytes, state)
        }
    }
}

/// The files a series delete with `delete_files` would remove: those backing no
/// other series' episode.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesOwnedFilesView {
    /// How many files.
    pub count: u64,
    /// Their total size in bytes.
    pub size_bytes: u64,
}

impl From<OwnedFiles> for SeriesOwnedFilesView {
    fn from(files: OwnedFiles) -> Self {
        Self {
            count: files.count,
            size_bytes: files.size_bytes,
        }
    }
}

/// Read view of one imported episode file.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct EpisodeFileView {
    /// Surrogate primary key.
    pub id: i64,
    /// Absolute path of the imported file.
    pub path: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Quality string the import resolved to, when classified.
    pub quality: Option<String>,
    /// Every episode the file backs, ascending. More than one entry means a
    /// season-pack / multi-episode file — deleting it removes it for all of
    /// them.
    pub episode_ids: Vec<i64>,
    /// When the file was imported (RFC3339).
    pub imported_at: String,
}

impl EpisodeFileView {
    /// Project an [`EpisodeFile`] onto the wire view with its full episode
    /// attachment set, supplied by the caller (the file row itself carries no
    /// episode links — they live in the join table).
    pub(crate) fn new(file: EpisodeFile, episode_ids: Vec<i64>) -> Self {
        Self {
            id: file.id,
            path: file.path,
            size_bytes: file.size_bytes,
            quality: file.quality.map(|tier| tier.as_str().to_owned()),
            episode_ids,
            imported_at: rfc3339::print(file.imported_at),
        }
    }
}

/// Read view of one episode-history row.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct EpisodeHistoryView {
    /// Surrogate primary key.
    pub id: i64,
    /// Owning episode.
    pub episode_id: i64,
    /// What happened (`grabbed`, `imported`, `upgraded`, `failed`, `deleted`).
    pub event: String,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// Quality string involved, when relevant.
    pub quality: Option<String>,
    /// Error message, when the event is a failure.
    pub error: Option<String>,
    /// When the event occurred (RFC3339).
    pub created_at: String,
}

impl From<EpisodeHistory> for EpisodeHistoryView {
    fn from(history: EpisodeHistory) -> Self {
        Self {
            id: history.id,
            episode_id: history.episode_id,
            event: history.kind.as_str().to_owned(),
            release_title: history.release_title,
            quality: history.quality.map(|tier| tier.as_str().to_owned()),
            error: history.error,
            created_at: rfc3339::print(history.created_at),
        }
    }
}

/// Full series-detail view: the series, its seasons with counts, and recent
/// history.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesDetailView {
    /// The tracked series.
    pub series: SeriesView,
    /// Whether the seasons that have not started download when they air; `null`
    /// for an ended series.
    #[schema(required = true)]
    pub new_seasons: Option<NewSeasonsView>,
    /// The series' seasons, each with its episode counts.
    pub seasons: Vec<SeasonDetailView>,
    /// Recent episode history across the series, newest first.
    pub recent_history: Vec<EpisodeHistoryView>,
}

/// What happens to a series' seasons that have not started.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct NewSeasonsView {
    /// Whether they download when they air.
    pub monitored: bool,
    /// The first of them this holds for: a listed season, else the one after the
    /// last listed.
    pub season_number: u32,
}

impl From<NewSeasons> for NewSeasonsView {
    fn from(new_seasons: NewSeasons) -> Self {
        Self {
            monitored: new_seasons.monitored(),
            season_number: new_seasons.number(),
        }
    }
}

/// What the detail read of a series' seasons beside their rows, by season id.
pub(crate) struct SeasonReads {
    /// Each season's state; one with no entry has no episode and is `available`.
    pub states: HashMap<i64, LibraryStateView>,
    /// The unmonitored seasons cider stopped watching at their cutoff that still
    /// meet it.
    pub best_quality_reached: HashSet<i64>,
    /// The seasons searched next as a season pack.
    pub pack_fallbacks: HashSet<i64>,
}

impl SeriesDetailView {
    pub(crate) fn assemble(
        detail: SeriesDetail,
        series_state: LibraryStateView,
        missing_episodes: u32,
        to_come: ToCome,
        new_seasons: Option<NewSeasons>,
        reads: &SeasonReads,
    ) -> Self {
        // The detail's series-wide counts are the sum of the per-season counts the
        // detail already carries — no extra query (the same N+1-free counts the
        // list pass would compute). Like the list's aggregates it reads over the
        // regular seasons: the Specials season keeps its own row in `seasons` but
        // is neither counted as a season nor summed into the totals.
        let regular_seasons = || {
            detail
                .seasons
                .iter()
                .filter(|season| season.season.number != SPECIALS_SEASON_NUMBER)
        };
        let downloaded_episodes = regular_seasons()
            .map(|season| season.downloaded_episodes)
            .sum();
        let total_episodes = regular_seasons().map(|season| season.total_episodes).sum();
        // Seasons that carry any episode, matching the list's season count.
        let season_count = regular_seasons()
            .filter(|season| season.total_episodes > 0)
            .map(|_| 1_u32)
            .sum();
        Self {
            series: SeriesView::with_counts(
                detail.series,
                SeriesCounts {
                    downloaded_episodes,
                    total_episodes,
                    season_count,
                    missing_episodes,
                },
                to_come,
                series_state,
            ),
            new_seasons: new_seasons.map(NewSeasonsView::from),
            seasons: detail
                .seasons
                .iter()
                .map(|season| SeasonDetailView::new(season, reads))
                .collect(),
            recent_history: detail
                .recent_history
                .into_iter()
                .map(EpisodeHistoryView::from)
                .collect(),
        }
    }
}

/// The wire outcome of a series metadata refresh: the refreshed series
/// view plus the counts of season / episode rows the refresh newly inserted.
///
/// Projects the port's `SeriesRefresh` — `new_seasons` / `new_episodes` count
/// only the rows the reconcile *inserted*; an in-place update of an existing
/// episode is not counted.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesRefreshView {
    /// The series after its metadata columns were refreshed from the provider.
    pub series: SeriesView,
    /// Seasons newly inserted by this refresh.
    pub new_seasons: u32,
    /// Episodes newly inserted by this refresh.
    pub new_episodes: u32,
}

impl From<SeriesRefresh> for SeriesRefreshView {
    fn from(refresh: SeriesRefresh) -> Self {
        Self {
            series: SeriesView::from(refresh.series),
            new_seasons: refresh.new_seasons,
            new_episodes: refresh.new_episodes,
        }
    }
}

/// Read view of a series metadata search candidate.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SeriesCandidateView {
    /// Display title.
    pub title: String,
    /// Original-language title, when it differs.
    pub original_title: Option<String>,
    /// First-air year, when known.
    pub year: Option<u16>,
    /// Short synopsis, when present.
    pub overview: Option<String>,
    /// TMDB identifier, when known (the add key).
    pub tmdb_id: Option<u32>,
    /// IMDb identifier, when linked.
    pub imdb_id: Option<String>,
    /// Poster artwork URL, when present.
    pub poster_url: Option<String>,
    /// The library's series of this TMDB id; `null` when it has none.
    #[schema(required = true)]
    pub library: Option<LibraryRefView>,
}

impl SeriesCandidateView {
    pub(crate) fn new(candidate: SeriesCandidate, library: Option<LibraryRefView>) -> Self {
        Self {
            title: candidate.title,
            original_title: candidate.original_title,
            year: candidate.year,
            overview: candidate.overview,
            tmdb_id: candidate.tmdb_id.map(cider_core::TmdbId::get),
            imdb_id: candidate.imdb_id.map(|id| id.as_str().to_owned()),
            poster_url: candidate.poster_url.map(|u| u.to_string()),
            library,
        }
    }
}

/// Read view of one calendar entry: an episode plus its owning series.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct CalendarEntryView {
    /// The episode airing in the window.
    pub episode: EpisodeView,
    /// The series the episode belongs to.
    pub series: SeriesView,
    /// The number of the season the episode belongs to — the "SxxEyy" subtitle.
    pub season_number: u16,
    /// How many episodes its season lists, aired or not, monitored or not.
    pub season_episode_count: u32,
    /// When the automatic search last searched the episode (RFC3339); `null`
    /// when it never did.
    #[schema(required = true)]
    pub last_search_at: Option<String>,
}

impl CalendarEntryView {
    /// Project a calendar entry onto the wire view at reference time `now`.
    ///
    /// The calendar does not read the download queue (a
    /// secondary surface), so the in-flight overlay is not applied here — an
    /// aired, file-less entry reads `missing`, a future one `upcoming`.
    pub(crate) fn with_now(entry: CalendarEntry, now: Timestamp) -> Self {
        // A calendar entry sits in its window by its own air date, so its
        // season's first air date is never read.
        let airing = EpisodeAiring::new(entry.episode.aired_at, None);
        let episode_state = cider_core::episode_state(entry.has_file, false, airing, now).into();
        Self {
            episode: EpisodeView::new(
                entry.episode,
                entry.has_file,
                entry.size_bytes,
                episode_state,
            ),
            series: SeriesView::from(entry.series),
            season_number: entry.season_number,
            season_episode_count: entry.season_episode_count,
            last_search_at: entry.last_search_at.map(rfc3339::print),
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use super::{
        EpisodeReads, EpisodeView, NextAiring, NextAiringView, SeriesCounts, SeriesView, ToCome,
    };
    use crate::library_state::LibraryStateView;
    use cider_core::{Episode, QualityTier, Series, SeriesStatus, TmdbId, TvdbId};
    use jiff::Timestamp;

    fn series() -> Series {
        Series {
            id: 7,
            tvdb_id: TvdbId::try_from(81189_u32).expect("tvdb"),
            tmdb_id: Some(TmdbId::try_from(1396_u32).expect("tmdb")),
            imdb_id: None,
            title: "Breaking Bad".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Ended,
            overview: None,
            network: Some("AMC".to_owned()),
            poster_url: url::Url::parse("https://image.example/poster.jpg").ok(),
            backdrop_url: None,
            monitored: true,
            quality_profile_id: 2,
            root_folder_id: 1,
            path: Some("/data/tv/Breaking Bad".to_owned()),
            added_at: Timestamp::from_second(1_000).expect("ts"),
            last_search_at: None,
            aliases: Vec::new(),
        }
    }

    #[test]
    fn series_view_projects_newtypes_and_status_to_scalars() {
        let view = SeriesView::from(series());
        assert_eq!(81189, view.tvdb_id);
        assert_eq!(Some(1396), view.tmdb_id);
        assert_eq!("ended", view.status);
        assert_eq!(Some("AMC".to_owned()), view.network);
        assert_eq!("1970-01-01T00:16:40+00:00", view.added_at);
        // Artwork is projected to a string URL; `From` defaults counts to 0/0.
        assert_eq!(
            Some("https://image.example/poster.jpg".to_owned()),
            view.poster_url,
        );
        assert_eq!(None, view.backdrop_url);
        assert_eq!(0, view.downloaded_episodes);
        assert_eq!(0, view.total_episodes);
        assert_eq!(0, view.season_count);
        assert_eq!(0, view.missing_episodes);
        assert_eq!(None, view.next_airing);
    }

    #[test]
    fn series_view_with_counts_carries_the_fraction() {
        let view = SeriesView::with_counts(
            series(),
            SeriesCounts {
                downloaded_episodes: 3,
                total_episodes: 8,
                season_count: 2,
                missing_episodes: 4,
            },
            ToCome {
                next_airing: Timestamp::from_second(2_000).ok().map(|at| NextAiring {
                    at,
                    season_number: 2,
                    episode_number: 9,
                }),
                announced_season: None,
            },
            LibraryStateView::Missing,
        );
        assert_eq!(LibraryStateView::Missing, view.state);
        assert_eq!(3, view.downloaded_episodes);
        assert_eq!(8, view.total_episodes);
        assert_eq!(2, view.season_count);
        assert_eq!(
            4, view.missing_episodes,
            "the view carries the missing count"
        );
        assert_eq!(
            Some(NextAiringView {
                at: "1970-01-01T00:33:20+00:00".to_owned(),
                season_number: 2,
                episode_number: 9,
            }),
            view.next_airing,
            "the view names the next airing episode and its day",
        );
    }

    #[test]
    fn only_a_series_that_has_not_ended_announces_a_season() {
        let announced = [
            SeriesStatus::Continuing,
            SeriesStatus::Upcoming,
            SeriesStatus::Ended,
        ]
        .map(|status| {
            SeriesView::with_counts(
                Series { status, ..series() },
                SeriesCounts::default(),
                ToCome {
                    next_airing: None,
                    announced_season: Some(5),
                },
                LibraryStateView::Available,
            )
            .announced_season
        });

        assert_eq!([Some(5), Some(5), None], announced);
    }

    #[test]
    fn episode_view_renders_air_date_as_rfc3339_and_carries_has_file() {
        let episode = Episode {
            id: 3,
            series_id: 7,
            season_id: 9,
            number: 7,
            absolute_number: Some(20),
            title: Some("One Minute".to_owned()),
            aired_at: Timestamp::from_second(2_000).ok(),
            monitored: true,
        };
        let view = EpisodeView::from_with_file(
            cider_storage::EpisodeWithFile {
                episode,
                has_file: true,
                size_bytes: Some(2_048),
                quality: Some(QualityTier::WebDl1080p),
            },
            LibraryStateView::Available,
            EpisodeReads {
                best_quality_reached: true,
                ..EpisodeReads::default()
            },
        );
        assert_eq!(LibraryStateView::Available, view.state);
        assert!(view.best_quality_reached);
        assert_eq!(7, view.number);
        assert_eq!(Some("1970-01-01T00:33:20+00:00".to_owned()), view.aired_at);
        assert!(
            view.has_file,
            "EpisodeWithFile threads has_file onto the view"
        );
        assert_eq!(
            Some(2_048),
            view.size_bytes,
            "EpisodeWithFile threads size_bytes onto the view"
        );
        assert_eq!(
            Some("WebDl1080p".to_owned()),
            view.quality,
            "the view carries the episode's file quality",
        );
    }
}
