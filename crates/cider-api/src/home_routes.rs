//! `GET /api/home` and `GET /api/downloads`: the conditions Home's attention
//! list shows, what arrived this week, the library totals beside them, and the
//! stuck grabs and the count of titles that got nothing of the Downloads screen.
//!
//! The server decides which conditions hold and their counts; the client owns
//! each row's copy, route and order. A condition that does not hold is `null`
//! (or an empty list), and a present row's headline count is at least one.

use std::collections::HashSet;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::Path;

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::error::CiderError;
use cider_core::{Health, LibraryState};
use cider_search::SourceCauseView;
use cider_storage::{
    Arrivals, ArrivedEpisodes, DownloadClientRecord, IndexerStreak, MovieFilter, ScanPhase,
    ScanReviewItem, SitOut, SourceCause, Storage, StuckGrab, TrackedMovie,
};
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use utoipa::ToSchema;

use crate::activity_routes::ActivityMediaView;
use crate::config_routes::root_folders::{self, ReadFolder, RootFolderStateView, RootStore};
use crate::config_routes::setup_status::{SetupFacts, SetupGapView};
use crate::folder::FolderJudge;
use crate::hardlinks::{HardlinkCheck, HardlinkVerdict, Hardlinks};
use crate::library_media::{LibraryMediaView, MissingSetting};
use crate::library_state::{InFlight, LibraryStateView};
use crate::music_routes::shelf;
use crate::operator_routes::OperatorRoutes;
use crate::scan_live::{RootWalk, ScanLive, ScanRootView};
use crate::subtitles_live::{SubtitleModelsView, SubtitlesLive};
use crate::time;
use crate::ws::EventHub;

const ROUTE_HOME: &str = "/api/home";
const ROUTE_DOWNLOADS: &str = "/api/downloads";

const STUCK_AFTER: SignedDuration = SignedDuration::from_hours(24 * 3);
const GOT_NOTHING_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 30);
const ARRIVED_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 7);
// A shorter run is cider waiting by itself; only a longer one is worth the operator's look on Home.
const SITTING_OUT_ATTENTION_AFTER: SignedDuration = SignedDuration::from_hours(6);
// A graphics card busy for a minute is no news.
const SUBTITLES_ATTENTION_AFTER: SignedDuration = SignedDuration::from_mins(5);
const REVIEW_LABELS: i64 = 5;

/// Everything Home shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct HomeView {
    /// The conditions that need the operator.
    pub attention: AttentionView,
    /// What cider's downloads brought in during the last 7 days.
    pub arrived: ArrivedView,
    /// What the library holds on disk.
    pub library: LibraryTotalsView,
    /// What the Settings item's health dot shows.
    pub settings_health: SettingsHealthView,
}

/// One field per attention condition; `null` or empty when it does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AttentionView {
    /// Enabled download clients that do not answer, by client id: cider could
    /// not read their queue for a minute, or a Test got no answer.
    pub clients_not_answering: Vec<SilentClientView>,
    /// Root folders that are not there, or that cider may not list, enter or
    /// write to, in root-folder order.
    pub root_folders_unusable: Vec<UnusableRootFolderView>,
    /// What the installation lacks and cannot work without, but a setting
    /// `scan_waiting` already names.
    pub setup_gaps: Vec<SetupGapView>,
    /// Enabled indexers whose run of failures began six hours ago or more, while
    /// it holds, by indexer id; a source a rate limit slows down or a bot
    /// challenge parks is never listed.
    pub source_sitting_out: Vec<SittingOutSourceView>,
    /// The models that make subtitles, once they gave no answer for five
    /// minutes while cider makes subtitles.
    #[schema(required = true)]
    pub subtitles_not_answering: Option<SubtitlesSilentView>,
    /// Library scan folders waiting for a decision.
    #[schema(required = true)]
    pub review_pending: Option<ReviewPendingView>,
    /// A running scan with a root waiting on a missing setting.
    #[schema(required = true)]
    pub scan_waiting: Option<ScanWaitingView>,
    /// Open grabs whose bytes have not moved for over three days.
    #[schema(required = true)]
    pub grabs_stuck: Option<GrabsStuckView>,
    /// Titles whose downloads failed in the last 30 days and that got nothing on
    /// that day or since.
    #[schema(required = true)]
    pub titles_got_nothing: Option<TitlesGotNothingView>,
    /// Root folders imports copy into from at least one download client, but
    /// those whose copies the operator accepted and those in
    /// `root_folders_unusable`.
    pub hardlinks_unavailable: Vec<HardlinkUnavailableView>,
    /// Monitored movies with no file and no download in flight.
    #[schema(required = true)]
    pub movies_missing: Option<MoviesMissingView>,
    /// Monitored albums missing a wanted track, with no download in flight.
    #[schema(required = true)]
    pub albums_missing: Option<AlbumsMissingView>,
}

/// An enabled download client that does not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SilentClientView {
    pub client_id: i64,
    pub name: String,
    /// When the first unanswered read of its queue, or Test, was made, Unix
    /// seconds.
    pub since: i64,
}

/// A root folder cider cannot use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct UnusableRootFolderView {
    pub root_folder_id: i64,
    pub path: String,
    pub media_type: LibraryMediaView,
    /// What is wrong with it; never `ready`.
    pub state: RootFolderStateView,
}

/// An enabled indexer that has sat out the default searches for six hours or
/// more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SittingOutSourceView {
    /// The indexer.
    pub indexer_id: i64,
    /// Its name.
    pub name: String,
    /// Why it sits out; never a rate limit or a bot challenge.
    pub cause: SourceCauseView,
    /// When its run began, Unix seconds.
    pub since: i64,
    /// Unix seconds: when a run of timeouts lets it back into the searches, or
    /// when cider checks it again.
    pub until: i64,
    /// Its newest searches that timed out, counted back to the newest that
    /// neither timed out nor was cut.
    pub timeouts_in_a_row: u32,
}

impl SittingOutSourceView {
    fn listed(streak: &IndexerStreak, run: &SitOut, now: Timestamp) -> Option<Self> {
        (is_a_failure(run.cause())
            && run.since() <= (now - SITTING_OUT_ATTENTION_AFTER).as_second())
        .then(|| Self {
            indexer_id: streak.indexer_id,
            name: streak.name.clone(),
            cause: run.cause().into(),
            since: run.since(),
            until: run.until(),
            timeouts_in_a_row: streak.timeouts_in_a_row,
        })
    }
}

/// The models that make subtitles do not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct SubtitlesSilentView {
    /// When the first unanswered request was made, Unix seconds.
    pub since: i64,
}

/// Pending library scan review rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReviewPendingView {
    /// How many rows are pending.
    #[schema(value_type = u64, minimum = 1)]
    pub count: NonZeroU64,
    /// The first five in queue order, each named by the title its parse found,
    /// else by its folder.
    pub labels: Vec<String>,
    /// Of them, the rows the running scan enqueued; 0 when no scan runs.
    pub this_scan: u64,
    /// The rows decided (adopted or skipped) since the last scan started, by the
    /// operator or by the scan itself; 0 before any scan.
    pub decided_since_scan: u64,
}

/// A running scan that waits on the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScanWaitingView {
    /// The missing settings, in root-folder order.
    pub waiting_for: Vec<MissingSetting>,
    /// Each root folder's progress.
    pub roots: Vec<ScanRootView>,
    /// Units this run sent to review so far.
    pub sent_to_review: i64,
}

/// Stuck grabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GrabsStuckView {
    /// How many.
    #[schema(value_type = usize, minimum = 1)]
    pub count: NonZeroUsize,
    /// The download clients holding them, in grab order.
    pub clients: Vec<String>,
    /// The libraries they were grabbed for, in grab order; a grab made for no
    /// library title adds none.
    pub kinds: Vec<ActivityMediaView>,
    /// Whether none of them moved a byte since it was grabbed.
    pub never_moved: bool,
}

/// Titles that got nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct TitlesGotNothingView {
    #[schema(value_type = u32, minimum = 1)]
    pub count: NonZeroU32,
}

/// A root folder imports copy into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct HardlinkUnavailableView {
    /// The root folder.
    pub root_folder_id: i64,
    /// Its path.
    pub path: String,
    /// The download clients whose imports into it copy.
    pub clients: Vec<String>,
}

/// Missing movies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoviesMissingView {
    /// Monitored movies whose state is missing or upcoming.
    #[schema(value_type = usize, minimum = 1)]
    pub count: NonZeroUsize,
    /// Of them, the missing ones out in cinemas alone.
    pub in_cinemas: usize,
    /// Of them, the upcoming ones: their release gate is still shut.
    pub waiting_for_release: usize,
}

/// Missing albums.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlbumsMissingView {
    /// Monitored albums whose state is missing.
    #[schema(value_type = usize, minimum = 1)]
    pub count: NonZeroUsize,
}

/// The movies, episodes and albums that arrived in the last 7 days, each once.
/// A file the library scan adopted, a better copy of a held title and a file
/// deleted since are no arrivals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ArrivedView {
    /// Newest arrival first.
    pub movies: Vec<ArrivedMovieView>,
    /// The series with an episode that arrived, newest arrival first.
    pub series: Vec<ArrivedSeriesView>,
    /// How many albums got a track.
    pub albums: u32,
}

/// A movie that arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ArrivedMovieView {
    pub id: i64,
    pub title: String,
    #[schema(required = true)]
    pub poster_url: Option<String>,
    /// When it last arrived, Unix seconds.
    pub arrived_at: i64,
}

/// A series with an episode that arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ArrivedSeriesView {
    pub id: i64,
    pub title: String,
    #[schema(required = true)]
    pub poster_url: Option<String>,
    pub episodes: ArrivedEpisodesView,
}

/// Which of a series' episodes arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArrivedEpisodesView {
    One {
        id: i64,
        season_number: u16,
        number: u16,
    },
    Several {
        #[schema(minimum = 2)]
        count: u32,
    },
}

impl From<Arrivals> for ArrivedView {
    fn from(arrivals: Arrivals) -> Self {
        Self {
            movies: arrivals
                .movies
                .into_iter()
                .map(|movie| ArrivedMovieView {
                    id: movie.movie_id,
                    title: movie.title,
                    poster_url: movie.poster_url,
                    arrived_at: movie.arrived_at,
                })
                .collect(),
            series: arrivals
                .series
                .into_iter()
                .map(|series| ArrivedSeriesView {
                    id: series.series_id,
                    title: series.title,
                    poster_url: series.poster_url,
                    episodes: series.episodes.into(),
                })
                .collect(),
            albums: arrivals.albums,
        }
    }
}

impl From<ArrivedEpisodes> for ArrivedEpisodesView {
    fn from(episodes: ArrivedEpisodes) -> Self {
        match episodes {
            ArrivedEpisodes::One {
                episode_id,
                season_number,
                number,
            } => Self::One {
                id: episode_id,
                season_number,
                number,
            },
            ArrivedEpisodes::Several(count) => Self::Several { count },
        }
    }
}

/// What the library holds on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryTotalsView {
    /// Movies with a file.
    pub movies: usize,
    /// Series with a file on an episode of a regular season.
    #[schema(value_type = usize)]
    pub series: u64,
    /// Artists with an album counted below.
    pub artists: u64,
    /// Albums with a track on disk; an optional one counts only on an album
    /// that has no other.
    pub albums: u64,
    /// Whether cider knows a movie, series or artist, on disk or not.
    pub has_titles: bool,
    /// Free bytes, counted once per store: root folders on one device, or whose
    /// filesystems report the same free bytes, share one; a root folder whose
    /// `state` is not `ready` adds nothing.
    pub free_bytes: u64,
}

/// The Settings item's health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SettingsHealthView {
    /// Enabled indexers whose run holds for a cause other than a rate limit or
    /// a bot challenge, however young the run.
    pub failing_sources: usize,
    /// Enabled download clients whose stored health is unhealthy.
    pub failing_clients: usize,
}

/// The Downloads screen's server half.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DownloadsView {
    /// Open grabs whose bytes have not moved for over three days, oldest first.
    pub stuck: Vec<StuckGrabView>,
    /// How many titles got nothing: their downloads failed in the last 30 days and
    /// nothing of them arrived on that day or since.
    pub titles_got_nothing: u32,
}

/// A stuck grab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StuckGrabView {
    /// The grab.
    pub grab_id: i64,
    /// The release title at grab time.
    pub title: String,
    /// The library title it was grabbed for, or `null`.
    #[schema(required = true)]
    pub target: Option<GrabTargetView>,
    /// The download client's name, or `null` once it is gone.
    #[schema(required = true)]
    pub client: Option<String>,
    /// Its queue item's `id`, which `DELETE /api/queue/{id}` removes, or `null`
    /// when the download client returned no handle for it.
    #[schema(required = true)]
    pub queue_id: Option<String>,
    /// Grab time, Unix seconds.
    pub grabbed_at: i64,
    /// When its bytes last moved, Unix seconds, or `null`.
    #[schema(required = true)]
    pub last_progress_at: Option<i64>,
}

impl From<StuckGrab> for StuckGrabView {
    fn from(grab: StuckGrab) -> Self {
        Self {
            grab_id: grab.grab_id,
            title: grab.title,
            target: grab.target.map(|target| GrabTargetView {
                kind: target.kind.into(),
                id: target.id,
            }),
            client: grab.client,
            queue_id: grab.external_id,
            grabbed_at: grab.grabbed_at,
            last_progress_at: grab.last_progress_at,
        }
    }
}

/// The library title a grab was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct GrabTargetView {
    /// Its library.
    pub kind: ActivityMediaView,
    /// Its row.
    pub id: i64,
}

pub fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(ROUTE_HOME, get(home))
        .route(ROUTE_DOWNLOADS, get(downloads))
}

/// `GET /api/home`: Home's attention conditions and library totals.
#[utoipa::path(
    get,
    path = "/api/home",
    tag = "home",
    operation_id = "getHome",
    responses(
        (status = 200, description = "What Home shows", body = HomeView),
        (status = 401, description = "The request is unauthenticated")
    )
)]
pub async fn home(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(hardlinks): State<Hardlinks>,
    State(scan_live): State<ScanLive>,
    State(subtitles_live): State<SubtitlesLive>,
    State(judge): State<FolderJudge>,
) -> Result<Json<HomeView>, CiderError> {
    let now = Timestamp::now();
    let in_flight = InFlight::read(&storage, &hub).await?;
    let sources = sources(&storage, now).await?;
    let download_clients = storage.download_clients().enabled().await?;
    let settings_health = SettingsHealthView {
        failing_sources: sources.failing,
        failing_clients: failing_clients(&download_clients),
    };
    let movies = storage.movies().list(&MovieFilter::default()).await?;
    let root_folders = root_folders::read_all(&storage, judge).await?;
    let scan_waiting = scan_waiting(&storage, &scan_live).await?;
    let attention = AttentionView {
        clients_not_answering: clients_not_answering(&download_clients),
        root_folders_unusable: root_folders_unusable(&root_folders),
        setup_gaps: setup_gaps(&SetupFacts::read(&storage).await?, scan_waiting.as_ref()),
        source_sitting_out: sources.listed,
        subtitles_not_answering: subtitles_silent(&storage, &subtitles_live, now).await?,
        review_pending: review_pending(&storage).await?,
        scan_waiting,
        grabs_stuck: grabs_stuck(&storage.grab_history().stuck(stuck_before(now)).await?),
        titles_got_nothing: NonZeroU32::new(titles_got_nothing(&storage, now).await?)
            .map(|count| TitlesGotNothingView { count }),
        hardlinks_unavailable: hardlinks_unavailable(&root_folders, &hardlinks.checks()),
        movies_missing: movies_missing(&movies, &in_flight, now),
        albums_missing: albums_missing(&storage, &in_flight, now).await?,
    };
    let arrived = storage
        .activity()
        .arrivals_since((now - ARRIVED_WINDOW).as_second())
        .await?
        .into();
    Ok(Json(HomeView {
        attention,
        arrived,
        library: library_totals(&storage, &movies, root_folders).await?,
        settings_health,
    }))
}

/// `GET /api/downloads`: the stuck grabs and how many titles got nothing.
#[utoipa::path(
    get,
    path = "/api/downloads",
    tag = "home",
    operation_id = "getDownloads",
    responses(
        (status = 200, description = "The Downloads screen's server half", body = DownloadsView),
        (status = 401, description = "The request is unauthenticated")
    )
)]
pub async fn downloads(State(storage): State<Storage>) -> Result<Json<DownloadsView>, CiderError> {
    let now = Timestamp::now();
    let stuck = storage
        .grab_history()
        .stuck(stuck_before(now))
        .await?
        .into_iter()
        .map(StuckGrabView::from)
        .collect();
    Ok(Json(DownloadsView {
        stuck,
        titles_got_nothing: titles_got_nothing(&storage, now).await?,
    }))
}

fn stuck_before(now: Timestamp) -> i64 {
    (now - STUCK_AFTER).as_second()
}

// Each distinct item of `items`, in the order it first appears.
fn first_seen<T, I>(items: I) -> Vec<T>
where
    I: IntoIterator<Item = T>,
    T: PartialEq,
{
    let mut seen = Vec::new();
    for item in items {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    seen
}

struct SittingOut {
    listed: Vec<SittingOutSourceView>,
    failing: usize,
}

// A rate limit is cider waiting the site out, and a bot challenge parks the source:
// neither is anything the operator fixes.
const fn is_a_failure(cause: SourceCause) -> bool {
    !cause.is_parked() && !matches!(cause, SourceCause::RateLimited)
}

async fn sources(storage: &Storage, now: Timestamp) -> Result<SittingOut, CiderError> {
    let streaks = storage.indexer_search_outcomes().streaks().await?;
    let holding = || {
        streaks.iter().filter_map(|streak| {
            streak
                .sit_out
                .as_ref()
                .filter(|run| run.holds(now.as_second()))
                .map(|run| (streak, run))
        })
    };
    let failing = holding()
        .filter(|(_streak, run)| is_a_failure(run.cause()))
        .count();
    let listed = holding()
        .filter_map(|(streak, run)| SittingOutSourceView::listed(streak, run, now))
        .collect();
    Ok(SittingOut { listed, failing })
}

fn failing_clients(enabled: &[DownloadClientRecord]) -> usize {
    enabled
        .iter()
        .filter(|client| client.health == Some(Health::Unhealthy))
        .count()
}

fn clients_not_answering(enabled: &[DownloadClientRecord]) -> Vec<SilentClientView> {
    enabled
        .iter()
        .filter_map(|client| {
            client.unread_since.map(|since| SilentClientView {
                client_id: client.id,
                name: client.name.clone(),
                since,
            })
        })
        .collect()
}

async fn subtitles_silent(
    storage: &Storage,
    live: &SubtitlesLive,
    now: Timestamp,
) -> Result<Option<SubtitlesSilentView>, CiderError> {
    match live.models() {
        Some(SubtitleModelsView::NotAnswering { since, .. })
            if since <= (now - SUBTITLES_ATTENTION_AFTER).as_second() =>
        {
            let settings = storage.subtitle_settings().get().await?;
            Ok(settings
                .choices
                .make_subtitles
                .then_some(SubtitlesSilentView { since }))
        }
        Some(SubtitleModelsView::NotAnswering { .. } | SubtitleModelsView::Answering) | None => {
            Ok(None)
        }
    }
}

async fn review_pending(storage: &Storage) -> Result<Option<ReviewPendingView>, CiderError> {
    let reviews = storage.scan_review_items();
    let pending = reviews.count_pending().await?;
    let Some(count) = NonZeroU64::new(pending) else {
        return Ok(None);
    };
    let labels = reviews
        .list_pending(REVIEW_LABELS, 0)
        .await?
        .iter()
        .map(review_label)
        .collect();
    let run = storage.scan_run().get().await?;
    let this_scan = match run.started_at {
        Some(started_at) if run.state == ScanPhase::Running => {
            reviews.count_pending_since(started_at).await?
        }
        _ => 0,
    };
    let decided_since_scan = match run.started_at {
        Some(started_at) => reviews.count_resolved_since(started_at).await?,
        None => 0,
    };
    Ok(Some(ReviewPendingView {
        count,
        labels,
        this_scan,
        decided_since_scan,
    }))
}

// The title the row's parse found (a movie's title, a series', an album's),
// else its folder or file name.
fn review_label(row: &ScanReviewItem) -> String {
    row.parsed_guess.as_ref().map_or_else(
        || {
            Path::new(&row.path).file_name().map_or_else(
                || row.path.clone(),
                |name| name.to_string_lossy().into_owned(),
            )
        },
        |guess| guess.title().to_owned(),
    )
}

async fn scan_waiting(
    storage: &Storage,
    scan_live: &ScanLive,
) -> Result<Option<ScanWaitingView>, CiderError> {
    let run = storage.scan_run().get().await?;
    if run.state != ScanPhase::Running {
        return Ok(None);
    }
    let roots = scan_live.roots(run.started_at, &storage.root_folders().list().await?);
    let waiting_for = first_seen(roots.iter().filter_map(|root| {
        if let RootWalk::Waiting {
            waiting_for: Some(setting),
        } = root.walk
        {
            Some(setting)
        } else {
            None
        }
    }));
    if waiting_for.is_empty() {
        return Ok(None);
    }
    Ok(Some(ScanWaitingView {
        waiting_for,
        roots,
        sent_to_review: run.needs_review,
    }))
}

fn setup_gaps(facts: &SetupFacts, scan: Option<&ScanWaitingView>) -> Vec<SetupGapView> {
    facts
        .gaps()
        .into_iter()
        .filter(|gap| {
            gap.setting()
                .is_none_or(|setting| scan.is_none_or(|scan| !scan.waiting_for.contains(&setting)))
        })
        .collect()
}

fn grabs_stuck(stuck: &[StuckGrab]) -> Option<GrabsStuckView> {
    let count = NonZeroUsize::new(stuck.len())?;
    Some(GrabsStuckView {
        count,
        clients: first_seen(stuck.iter().filter_map(|grab| grab.client.clone())),
        kinds: first_seen(
            stuck
                .iter()
                .filter_map(|grab| grab.target.map(|target| target.kind.into())),
        ),
        never_moved: stuck.iter().all(|grab| grab.last_progress_at.is_none()),
    })
}

async fn titles_got_nothing(storage: &Storage, now: Timestamp) -> Result<u32, CiderError> {
    storage
        .activity()
        .titles_without_arrival_since(
            (now - GOT_NOTHING_WINDOW).as_second(),
            time::day_offset(now),
        )
        .await
        .map_err(CiderError::from)
}

fn root_folders_unusable(root_folders: &[ReadFolder]) -> Vec<UnusableRootFolderView> {
    root_folders
        .iter()
        .filter(|read| read.state != RootFolderStateView::Ready)
        .map(|read| UnusableRootFolderView {
            root_folder_id: read.folder.id,
            path: read.folder.path.clone(),
            media_type: read.folder.media_type.into(),
            state: read.state,
        })
        .collect()
}

fn hardlinks_unavailable(
    root_folders: &[ReadFolder],
    checks: &[HardlinkCheck],
) -> Vec<HardlinkUnavailableView> {
    root_folders
        .iter()
        .filter(|read| {
            read.state == RootFolderStateView::Ready && read.folder.copies_accepted_at.is_none()
        })
        .filter_map(|read| {
            let clients: Vec<String> = checks
                .iter()
                .filter(|check| {
                    check.root_folder_id == read.folder.id
                        && check.verdict == HardlinkVerdict::Copies
                })
                .map(|check| check.client.clone())
                .collect();
            (!clients.is_empty()).then(|| HardlinkUnavailableView {
                root_folder_id: read.folder.id,
                path: read.folder.path.clone(),
                clients,
            })
        })
        .collect()
}

fn movies_missing(
    movies: &[TrackedMovie],
    in_flight: &InFlight,
    now: Timestamp,
) -> Option<MoviesMissingView> {
    let mut count = 0;
    let mut in_cinemas = 0;
    let mut waiting_for_release = 0;
    for tracked in movies.iter().filter(|tracked| tracked.movie.monitored) {
        match crate::movie_routes::lists::movie_library_state(tracked, in_flight, now) {
            LibraryStateView::Missing => {
                count += 1;
                in_cinemas += usize::from(
                    tracked
                        .movie
                        .release_dates()
                        .only_in_cinemas_since(now)
                        .is_some(),
                );
            }
            LibraryStateView::Upcoming => {
                count += 1;
                waiting_for_release += 1;
            }
            LibraryStateView::Available | LibraryStateView::Downloading => {}
        }
    }
    NonZeroUsize::new(count).map(|count| MoviesMissingView {
        count,
        in_cinemas,
        waiting_for_release,
    })
}

async fn albums_missing(
    storage: &Storage,
    in_flight: &InFlight,
    now: Timestamp,
) -> Result<Option<AlbumsMissingView>, CiderError> {
    let count = shelf::monitored(storage, in_flight, now)
        .await?
        .iter()
        .filter(|shelved| shelved.state == LibraryState::Missing)
        .count();
    Ok(NonZeroUsize::new(count).map(|count| AlbumsMissingView { count }))
}

async fn library_totals(
    storage: &Storage,
    movies: &[TrackedMovie],
    root_folders: Vec<ReadFolder>,
) -> Result<LibraryTotalsView, CiderError> {
    let music = storage.albums().shelf_totals().await?;
    let has_titles = !movies.is_empty()
        || storage.series().count().await? != 0
        || storage.artists().count().await? != 0;
    let free_bytes = free_once_per_store(root_folders.into_iter().filter_map(|read| read.store))
        .ok_or_else(|| {
            CiderError::Internal("the root folders' free bytes overflow u64".to_owned())
        })?;
    Ok(LibraryTotalsView {
        movies: movies
            .iter()
            .filter(|tracked| tracked.last_imported_at.is_some())
            .count(),
        series: storage.episodes().series_holding_files().await?,
        artists: music.artists,
        albums: music.albums,
        has_titles,
        free_bytes,
    })
}

// Datasets of one ZFS pool and subvolumes of one btrfs volume each report their
// shared free space under their own device, so equal free bytes mark one store
// too; two separate filesystems with byte-identical free space count once.
fn free_once_per_store<T>(stores: T) -> Option<u64>
where
    T: IntoIterator<Item = RootStore>,
{
    let mut devices = HashSet::new();
    let mut available = HashSet::new();
    stores
        .into_iter()
        .filter(|store| {
            let new_device = devices.insert(store.device);
            let new_available = available.insert(store.available);
            new_device && new_available
        })
        .map(|store| store.available)
        .try_fold(0_u64, u64::checked_add)
}

#[cfg(test)]
mod test {
    use super::{RootStore, free_once_per_store};

    #[test]
    fn roots_reporting_the_same_free_bytes_count_them_once() {
        assert_eq!(
            Some(14_682_577_436_672),
            free_once_per_store([store(46, 14_682_577_436_672), store(47, 14_682_577_436_672),]),
            "two datasets of one pool, each with its own device, share the pool's free space",
        );
    }

    #[test]
    fn roots_on_separate_stores_add_up() {
        assert_eq!(
            Some(150),
            free_once_per_store([store(1, 100), store(2, 50)])
        );
    }

    #[test]
    fn roots_on_one_device_count_it_once() {
        assert_eq!(
            Some(100),
            free_once_per_store([store(1, 100), store(1, 100)])
        );
    }

    #[test]
    fn roots_on_one_device_count_its_first_reading_once() {
        assert_eq!(
            Some(100),
            free_once_per_store([store(1, 100), store(1, 99)]),
            "two roots on one filesystem read moments apart while something writes",
        );
    }

    #[test]
    fn free_bytes_past_u64_are_none() {
        assert_eq!(None, free_once_per_store([store(1, u64::MAX), store(2, 1)]));
    }

    fn store(device: u64, available: u64) -> RootStore {
        RootStore { device, available }
    }
}
