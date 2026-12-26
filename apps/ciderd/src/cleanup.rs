//! The DB-driven watched-media cleanup engine.
//!
//! Each firing cleans, or in report-only mode only reports, every item that
//! **all** of these hold for:
//!
//! - the *included* Plex accounts the operator's quorum rule asks for (at
//!   least half of them, or any two) watched it,
//! - those watches are of the item in its current form, and
//! - the most recent watch is at least `margin_hours` in the past.
//!
//! Movies are deleted with their files; episodes are unmonitored and their
//! files removed while the series stays tracked, a file shared with an
//! episode that is not cleaned staying on disk. Music is never touched.
//! Anything that does not resolve cleanly is **skipped**, never guessed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use cider_api::config_routes::settings;
use cider_api::config_routes::settings::MIN_CLEANUP_MARGIN_HOURS;
use cider_api::{
    CleanupAccount, CleanupEpisode, CleanupError, CleanupMovie, CleanupPort, CleanupReport,
    CleanupRunMode, ManualCleanupRun, WatchAccounts,
};
use cider_core::{
    DAY, EpisodeHistory, EpisodeHistoryKind, MediaType, MovieHistory, MovieHistoryKind, QualityTier,
};
use cider_events::{
    CleanedEpisode, CleanedMovie, Event, EventBus, LibraryChange, LibraryChangeAction,
    LibraryPublisher, MediaCleaned,
};
use cider_http::error::HttpError;
use cider_import::TitleLevel;
use cider_mediaserver::{
    PlexAccount, PlexClient, PlexError, PlexHistoryEntry, PlexItemMeta, PlexWatchKind,
};
use cider_search::AdapterCache;
use cider_storage::{
    CleanupSettings, LeftDownloads, NewCleanupRun, NewEpisodeHistory, REMOVED_AFTER_WATCHING,
    Storage,
};
use jiff::civil::{Time, Weekday};
use jiff::{Timestamp, Zoned};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tracing::Instrument as _;

use crate::library_publisher;

const HISTORY_PAGE_SIZE: u64 = 200;
// A server with more history is truncated LOUDLY (warn + counted) rather than silently.
const MAX_HISTORY_PAGES: u64 = 250;

const MODE_REPORT: &str = "report";
const MODE_EXECUTE: &str = "execute";

const POLL_INTERVAL: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, PartialEq, Eq)]
struct CleanupPolicy {
    report_only: bool,
    required_watchers: u64,
    included: BTreeSet<i64>,
    margin_hours: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CleanupSchedule {
    at: Time,
    weekday: Option<Weekday>,
}

fn resolve_policy(settings: &CleanupSettings, report_only_override: Option<bool>) -> CleanupPolicy {
    let watch = WatchAccounts::of(&settings.watch_accounts);
    CleanupPolicy {
        report_only: report_only_override.unwrap_or(settings.report_only),
        required_watchers: watch.quorum(settings.watch_quorum_rule),
        included: watch.ids(),
        margin_hours: clamped_margin_hours(settings.margin_hours),
    }
}

// A row below the floor would collapse the guard and delete the moment the watch quorum flips, so the consumer re-applies the floor and warns.
#[must_use]
fn clamped_margin_hours(stored: i64) -> u32 {
    let floor = i64::from(MIN_CLEANUP_MARGIN_HOURS);
    if stored < floor {
        tracing::warn!(
            field = "margin_hours",
            stored,
            floored_to = floor,
            "[cleanup] stored safety margin below the write-boundary floor; clamping (a non-REST \
             writer bypassed validation)",
        );
    }
    settings::effective_cleanup_margin_hours(stored)
}

fn resolve_schedule(settings: &CleanupSettings) -> Result<CleanupSchedule, String> {
    let at = Time::strptime("%H:%M", settings.schedule_time.trim())
        .map_err(|_err| format!("schedule_time is not HH:MM: {}", settings.schedule_time))?;
    let weekday = match settings.cadence.as_str() {
        "daily" => None,
        "weekly" => {
            Some(weekday_from_index(settings.weekday.ok_or_else(|| {
                "weekly cadence requires a weekday".to_owned()
            })?)?)
        }
        other => return Err(format!("unknown cadence `{other}`")),
    };
    Ok(CleanupSchedule { at, weekday })
}

fn weekday_from_index(index: i64) -> Result<Weekday, String> {
    i8::try_from(index)
        .ok()
        .and_then(|raw| Weekday::from_monday_zero_offset(raw).ok())
        .ok_or_else(|| format!("weekday index {index} out of range 0..=6"))
}

fn duration_until_next(schedule: &CleanupSchedule, now: &Zoned) -> Duration {
    let today_fire = now
        .time_zone()
        .to_ambiguous_zoned(now.date().to_datetime(schedule.at))
        .unambiguous()
        .unwrap_or_else(|_ambiguous| now.clone());
    let next = schedule.weekday.map_or_else(
        || next_daily(today_fire.clone(), now),
        |target| next_weekly(&today_fire, now, target),
    );
    Duration::try_from(next.duration_since(now)).unwrap_or(POLL_INTERVAL)
}

fn next_daily(today_fire: Zoned, now: &Zoned) -> Zoned {
    if &today_fire > now {
        today_fire
    } else {
        today_fire + DAY
    }
}

fn next_weekly(today_fire: &Zoned, now: &Zoned, target: Weekday) -> Zoned {
    let today_index = i32::from(now.weekday().to_monday_zero_offset());
    let target_index = i32::from(target.to_monday_zero_offset());
    let mut days_ahead = (target_index - today_index).rem_euclid(7);
    if &(today_fire + DAY * days_ahead) <= now {
        days_ahead += 7;
    }
    today_fire + DAY * days_ahead
}

/// The DB-driven cleanup loop. A policy or cadence change applies without a
/// restart. Idle until `enabled` is set.
pub async fn run_cleanup_loop(engine: CleanupEngine) {
    loop {
        let settings = match engine.storage.cleanup_settings().get().await {
            Ok(settings) => settings,
            Err(err) => {
                tracing::warn!(error = %err, "[cleanup] settings read failed; retrying");
                tokio::time::sleep(POLL_INTERVAL).await;
                continue;
            }
        };
        if !settings.enabled {
            tokio::time::sleep(POLL_INTERVAL).await;
            continue;
        }
        let schedule = match resolve_schedule(&settings) {
            Ok(schedule) => schedule,
            Err(reason) => {
                tracing::error!(
                    reason,
                    "[cleanup] invalid schedule; job idle until corrected"
                );
                tokio::time::sleep(POLL_INTERVAL).await;
                continue;
            }
        };
        let wait = duration_until_next(&schedule, &Zoned::now());
        if POLL_INTERVAL < wait {
            tokio::time::sleep(POLL_INTERVAL).await;
            continue;
        }
        tokio::time::sleep(wait).await;
        engine.fire().await;
        // Sleep past the fire time so the next `duration_until_next` rolls to
        // the following occurrence rather than re-firing this one.
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

// The run ended, and its report is not among the recorded runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cider could not save the report. Its log says why.")]
struct ReportUnsaved;

// Why a run stopped with nothing planned, in the words its report carries; the
// cause itself is only logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum RunFailure {
    #[error("Plex did not accept cider's token. Check it under Settings → Media servers.")]
    PlexToken,
    #[error("Plex took too long to answer.")]
    PlexTimeout,
    #[error("cider could not reach Plex. Check that it is running.")]
    PlexUnreachable,
    #[error("cider could not read what it needs from Plex. Its log says why.")]
    PlexUnread,
    #[error("Plex lists no accounts, so there are no watches to count.")]
    NoAccounts,
    #[error("cider could not match the watch history to the library. Its log says why.")]
    Planning,
}

impl From<&PlexError> for RunFailure {
    fn from(err: &PlexError) -> Self {
        match err {
            PlexError::AuthFailed { .. } => Self::PlexToken,
            PlexError::Unreachable {
                source: HttpError::Timeout,
            } => Self::PlexTimeout,
            PlexError::Unreachable {
                source: HttpError::Connect(_),
            } => Self::PlexUnreachable,
            PlexError::Unreachable { .. }
            | PlexError::Redirected
            | PlexError::NotFound { .. }
            | PlexError::EgressRefused { .. }
            | PlexError::Rejected { .. }
            | PlexError::Other { .. } => Self::PlexUnread,
        }
    }
}

impl From<&PlanError> for RunFailure {
    fn from(err: &PlanError) -> Self {
        match err {
            PlanError::Plex(err) => Self::from(err),
            PlanError::Storage(_) | PlanError::File(_) => Self::Planning,
        }
    }
}

struct MoviePlan {
    movie_id: i64,
    title: String,
    files: Vec<PlannedFile>,
}

struct EpisodePlan {
    episode_id: i64,
    series_id: i64,
    series_title: String,
    season: u16,
    number: u16,
    monitored: bool,
    files: Vec<PlannedEpisodeFile>,
}

struct PlannedFile {
    path: String,
    bytes: u64,
}

struct PlannedEpisodeFile {
    file_id: i64,
    path: String,
    bytes: u64,
    quality: Option<QualityTier>,
    grab_id: Option<i64>,
    backed_episodes: Vec<i64>,
    deletable: bool,
}

struct CleanupPlan {
    movies: Vec<MoviePlan>,
    episodes: Vec<EpisodePlan>,
    skipped: u32,
}

async fn run_once(
    storage: &Storage,
    clients: &AdapterCache,
    event_bus: &EventBus,
    library: &dyn LibraryPublisher,
    plex: &PlexClient,
    policy: &CleanupPolicy,
) -> Result<(), ReportUnsaved> {
    let now = Timestamp::now();
    let ran_at = now.as_second();
    let date = report_date(now);
    let mode = if policy.report_only {
        MODE_REPORT
    } else {
        MODE_EXECUTE
    };

    let (accounts, entries) = match sweep_plex(plex).await {
        Ok(swept) => swept,
        Err(err) => {
            tracing::error!(error = %err, "[cleanup] plex sweep failed; nothing cleaned");
            return finish(
                storage,
                event_bus,
                ran_at,
                &date,
                mode,
                aborted_report(Vec::new(), RunFailure::from(&err)),
            )
            .await;
        }
    };
    let account_views: Vec<CleanupAccount> = accounts
        .iter()
        .map(|account| CleanupAccount {
            id: account.id,
            name: account.name.clone(),
        })
        .collect();
    if accounts.is_empty() {
        tracing::error!("[cleanup] plex reported zero accounts; nothing cleaned");
        return finish(
            storage,
            event_bus,
            ran_at,
            &date,
            mode,
            aborted_report(account_views, RunFailure::NoAccounts),
        )
        .await;
    }
    let required = policy.required_watchers;
    let cutoff = ran_at - i64::from(policy.margin_hours) * 3600;
    let groups = group_history(&entries, &policy.included);
    let eligible = eligible_keys(&groups, required, cutoff);
    tracing::info!(
        accounts = accounts.len(),
        included = policy.included.len(),
        required_watchers = required,
        history_rows = entries.len(),
        watched_items = groups.len(),
        eligible = eligible.len(),
        "[cleanup] sweep complete"
    );

    let plan = match build_plan(storage, plex, &eligible, required).await {
        Ok(plan) => plan,
        Err(err) => {
            tracing::error!(error = %err, "[cleanup] planning failed; nothing cleaned");
            return finish(
                storage,
                event_bus,
                ran_at,
                &date,
                mode,
                aborted_report(account_views, RunFailure::from(&err)),
            )
            .await;
        }
    };
    log_plan(mode, &plan);

    let executed = if policy.report_only {
        Executed::default()
    } else {
        execute_plan(storage, clients, library, &plan).await
    };
    let report = plan_report(&plan, &executed, account_views);
    finish(storage, event_bus, ran_at, &date, mode, report).await
}

fn log_plan(mode: &str, plan: &CleanupPlan) {
    for movie in &plan.movies {
        tracing::info!(
            mode,
            movie_id = movie.movie_id,
            title = %movie.title,
            files = movie.files.len(),
            "[cleanup] movie fully watched — delete with files"
        );
    }
    for episode in &plan.episodes {
        tracing::info!(
            mode,
            series = %episode.series_title,
            season = episode.season,
            episode = episode.number,
            files = episode.files.len(),
            "[cleanup] episode fully watched — unmonitor + delete file"
        );
    }
}

async fn finish(
    storage: &Storage,
    event_bus: &EventBus,
    ran_at: i64,
    date: &str,
    mode: &str,
    report: CleanupReport,
) -> Result<(), ReportUnsaved> {
    let saved = match serde_json::to_string(&report) {
        Ok(json) => storage
            .cleanup_runs()
            .record(&NewCleanupRun {
                ran_at,
                mode: mode.to_owned(),
                report: json,
            })
            .await
            .map_err(|err| {
                tracing::warn!(error = %err, "[cleanup] run report persist failed");
                ReportUnsaved
            }),
        Err(err) => {
            tracing::warn!(error = %err, "[cleanup] run report serialize failed");
            Err(ReportUnsaved)
        }
    };
    publish(event_bus, report_to_event(date.to_owned(), mode, &report));
    saved
}

async fn sweep_plex(
    plex: &PlexClient,
) -> Result<(Vec<PlexAccount>, Vec<PlexHistoryEntry>), PlexError> {
    let accounts = plex.accounts().await?;
    tracing::info!(
        accounts = accounts.len(),
        names = ?accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        "[cleanup] plex accounts"
    );
    let mut entries = Vec::new();
    let mut start = 0_u64;
    for page_index in 0..MAX_HISTORY_PAGES {
        let page = plex.history_page(start, HISTORY_PAGE_SIZE).await?;
        let fetched = u64::try_from(page.entries.len()).unwrap_or(u64::MAX);
        entries.extend(page.entries);
        start += fetched;
        if fetched == 0 || page.total_size <= start {
            break;
        }
        if page_index + 1 == MAX_HISTORY_PAGES {
            tracing::warn!(
                fetched = start,
                total = page.total_size,
                "[cleanup] history truncated at the page cap; older rows not considered"
            );
        }
    }
    Ok((accounts, entries))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct WatchGroup {
    kind: Option<PlexWatchKind>,
    // Each included account's most recent view of the key (Unix seconds).
    last_viewed_by: BTreeMap<i64, i64>,
}

impl WatchGroup {
    // How many included accounts viewed the key after `since` (Unix seconds), or at all when `since` is `None`.
    fn watchers_since(&self, since: Option<i64>) -> u64 {
        let watchers = self
            .last_viewed_by
            .values()
            .filter(|&&viewed_at| since.is_none_or(|start| start < viewed_at))
            .count();
        u64::try_from(watchers).unwrap_or(u64::MAX)
    }

    // The newest included view of the key (Unix seconds).
    fn last_viewed(&self) -> i64 {
        self.last_viewed_by
            .values()
            .copied()
            .max()
            .unwrap_or_default()
    }
}

// Music/clip rows never enter the map — the cleanup cannot touch what it never sees.
fn group_history(
    entries: &[PlexHistoryEntry],
    included: &BTreeSet<i64>,
) -> BTreeMap<String, WatchGroup> {
    let mut groups: BTreeMap<String, WatchGroup> = BTreeMap::new();
    for entry in entries {
        if !matches!(entry.kind, PlexWatchKind::Movie | PlexWatchKind::Episode) {
            continue;
        }
        let (Some(rating_key), Some(account_id), Some(viewed_at)) =
            (&entry.rating_key, entry.account_id, entry.viewed_at)
        else {
            continue;
        };
        if !included.contains(&account_id) {
            continue;
        }
        let group = groups.entry(rating_key.clone()).or_default();
        group.kind = Some(entry.kind);
        group
            .last_viewed_by
            .entry(account_id)
            .and_modify(|latest| *latest = (*latest).max(viewed_at))
            .or_insert(viewed_at);
    }
    groups
}

#[derive(Debug, PartialEq, Eq)]
struct EligibleKey<'groups> {
    rating_key: &'groups str,
    kind: PlexWatchKind,
    watch: &'groups WatchGroup,
}

// `cutoff` is the newest `last_viewed` still eligible (Unix seconds).
fn eligible_keys(
    groups: &BTreeMap<String, WatchGroup>,
    required: u64,
    cutoff: i64,
) -> Vec<EligibleKey<'_>> {
    groups
        .iter()
        .filter(|(_key, group)| required <= group.watchers_since(None))
        .filter(|(_key, group)| group.last_viewed() <= cutoff)
        .filter_map(|(key, group)| {
            group.kind.map(|kind| EligibleKey {
                rating_key: key,
                kind,
                watch: group,
            })
        })
        .collect()
}

// Per-item resolution failures (vanished Plex item, missing GUID, no library match, unreadable history) are counted skips; only a storage/transport failure during resolution aborts.
async fn build_plan(
    storage: &Storage,
    plex: &PlexClient,
    eligible: &[EligibleKey<'_>],
    required: u64,
) -> Result<CleanupPlan, PlanError> {
    let mut plan = CleanupPlan {
        movies: Vec::new(),
        episodes: Vec::new(),
        skipped: 0,
    };
    // Show-level metadata is shared by every episode of the show; cache it so
    // a binged season costs one grandparent lookup, not one per episode.
    let mut show_cache: HashMap<String, Option<PlexItemMeta>> = HashMap::new();
    for &EligibleKey {
        rating_key,
        kind,
        watch,
    } in eligible
    {
        let Some(meta) = plex.item_meta(rating_key).await? else {
            tracing::debug!(rating_key, "[cleanup] plex item vanished; skipped");
            plan.skipped += 1;
            continue;
        };
        let resolved = match kind {
            PlexWatchKind::Movie => plan_movie(storage, &meta).await?,
            PlexWatchKind::Episode => plan_episode(storage, plex, &meta, &mut show_cache).await?,
            PlexWatchKind::Other => Resolution::Skipped,
        };
        match narrow_to_current_file(storage, resolved, watch, required).await {
            Resolution::Movie(movie) => plan.movies.push(movie),
            Resolution::Episode(episode) => plan.episodes.push(episode),
            Resolution::Nothing => {}
            Resolution::Skipped => plan.skipped += 1,
        }
    }
    apply_shared_file_guard(&mut plan.episodes);
    Ok(plan)
}

enum Resolution {
    Movie(MoviePlan),
    Episode(EpisodePlan),
    Nothing,
    Skipped,
}

async fn plan_movie(storage: &Storage, meta: &PlexItemMeta) -> Result<Resolution, PlanError> {
    let Some(tmdb) = meta.tmdb_id else {
        tracing::debug!(title = %meta.title, "[cleanup] movie has no tmdb guid; skipped");
        return Ok(Resolution::Skipped);
    };
    let Some(movie) = storage.movies().by_tmdb_id(tmdb).await? else {
        tracing::debug!(title = %meta.title, "[cleanup] movie not in the library; skipped");
        return Ok(Resolution::Skipped);
    };
    let files = storage
        .movie_files()
        .by_movie(movie.id)
        .await?
        .into_iter()
        .map(|file| PlannedFile {
            path: file.path,
            bytes: file.size_bytes,
        })
        .collect();
    Ok(Resolution::Movie(MoviePlan {
        movie_id: movie.id,
        title: movie.title,
        files,
    }))
}

async fn plan_episode(
    storage: &Storage,
    plex: &PlexClient,
    meta: &PlexItemMeta,
    show_cache: &mut HashMap<String, Option<PlexItemMeta>>,
) -> Result<Resolution, PlanError> {
    let (Some(show_key), Some(season_number), Some(episode_number)) = (
        meta.grandparent_rating_key.as_deref(),
        meta.season_number,
        meta.episode_number,
    ) else {
        tracing::debug!(title = %meta.title, "[cleanup] episode lacks show/position; skipped");
        return Ok(Resolution::Skipped);
    };
    let show = if let Some(cached) = show_cache.get(show_key) {
        cached.clone()
    } else {
        let fetched = plex.item_meta(show_key).await?;
        show_cache.insert(show_key.to_owned(), fetched.clone());
        fetched
    };
    let Some(tvdb) = show.as_ref().and_then(|show| show.tvdb_id) else {
        tracing::debug!(title = %meta.title, "[cleanup] show has no tvdb guid; skipped");
        return Ok(Resolution::Skipped);
    };
    let Some(series) = storage.series().by_tvdb_id(tvdb).await? else {
        tracing::debug!(title = %meta.title, "[cleanup] series not in the library; skipped");
        return Ok(Resolution::Skipped);
    };
    let Some(season) = storage
        .seasons()
        .by_series_and_number(series.id, season_number)
        .await?
    else {
        tracing::debug!(title = %meta.title, "[cleanup] season not in the library; skipped");
        return Ok(Resolution::Skipped);
    };
    let Some(episode) = storage
        .episodes()
        .by_season_and_number(season.id, episode_number)
        .await?
    else {
        tracing::debug!(title = %meta.title, "[cleanup] episode not in the library; skipped");
        return Ok(Resolution::Skipped);
    };
    let file_rows = storage.episode_files().for_episode(episode.id).await?;
    if !episode.monitored && file_rows.is_empty() {
        return Ok(Resolution::Nothing);
    }
    let mut files = Vec::with_capacity(file_rows.len());
    for file in file_rows {
        let backed_episodes = storage.episode_files().episode_ids(file.id).await?;
        files.push(PlannedEpisodeFile {
            file_id: file.id,
            path: file.path,
            bytes: file.size_bytes,
            quality: file.quality,
            grab_id: file.grab_id,
            backed_episodes,
            deletable: true,
        });
    }
    Ok(Resolution::Episode(EpisodePlan {
        episode_id: episode.id,
        series_id: series.id,
        series_title: series.title,
        season: season_number,
        number: episode_number,
        monitored: episode.monitored,
        files,
    }))
}

// Plex keeps an item's rating key across a file replacement, so the whole-history quorum can rest on views of a file the library has since deleted.
async fn narrow_to_current_file(
    storage: &Storage,
    resolved: Resolution,
    watch: &WatchGroup,
    required: u64,
) -> Resolution {
    match resolved {
        Resolution::Movie(movie) => narrow_movie(storage, movie, watch, required).await,
        Resolution::Episode(episode) => narrow_episode(storage, episode, watch, required).await,
        Resolution::Nothing | Resolution::Skipped => resolved,
    }
}

// The cleanup deletes a movie with its row (history cascades), so a movie the operator adds back starts a fresh trail.
async fn narrow_movie(
    storage: &Storage,
    movie: MoviePlan,
    watch: &WatchGroup,
    required: u64,
) -> Resolution {
    match storage.movie_history().by_movie(movie.movie_id).await {
        Ok(history) => {
            let events: Vec<FileEvent> = history.iter().map(FileEvent::from).collect();
            let since = presence_start(&events);
            let watchers = watch.watchers_since(since);
            if required <= watchers {
                Resolution::Movie(movie)
            } else {
                tracing::info!(
                    movie_id = movie.movie_id,
                    title = %movie.title,
                    presence_since = ?since,
                    watchers,
                    required,
                    "[cleanup] movie watched by the quorum only before it was last deleted or \
                     re-acquired; kept"
                );
                Resolution::Nothing
            }
        }
        Err(err) => {
            tracing::warn!(
                movie_id = movie.movie_id,
                title = %movie.title,
                error = %err,
                "[cleanup] movie history unreadable; skipped"
            );
            Resolution::Skipped
        }
    }
}

// A cleanup or operator file delete leaves a `deleted` row behind.
async fn narrow_episode(
    storage: &Storage,
    episode: EpisodePlan,
    watch: &WatchGroup,
    required: u64,
) -> Resolution {
    match storage
        .episode_history()
        .by_episode(episode.episode_id)
        .await
    {
        Ok(history) => {
            let events: Vec<FileEvent> = history.iter().map(FileEvent::from).collect();
            let since = presence_start(&events);
            let watchers = watch.watchers_since(since);
            if required <= watchers {
                Resolution::Episode(episode)
            } else {
                tracing::info!(
                    episode_id = episode.episode_id,
                    series = %episode.series_title,
                    season = episode.season,
                    episode = episode.number,
                    presence_since = ?since,
                    watchers,
                    required,
                    "[cleanup] episode watched by the quorum only before it was last deleted or \
                     re-acquired; kept"
                );
                Resolution::Nothing
            }
        }
        Err(err) => {
            tracing::warn!(
                episode_id = episode.episode_id,
                series = %episode.series_title,
                season = episode.season,
                episode = episode.number,
                error = %err,
                "[cleanup] episode history unreadable; skipped"
            );
            Resolution::Skipped
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileEvent {
    kind: FileEventKind,
    // When the row was recorded (Unix seconds).
    at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileEventKind {
    Grabbed,
    Imported,
    Upgraded,
    Failed,
    Deleted,
}

impl From<&MovieHistory> for FileEvent {
    fn from(row: &MovieHistory) -> Self {
        let kind = match row.event {
            MovieHistoryKind::Grabbed => FileEventKind::Grabbed,
            MovieHistoryKind::Imported => FileEventKind::Imported,
            MovieHistoryKind::Upgraded => FileEventKind::Upgraded,
            MovieHistoryKind::Failed => FileEventKind::Failed,
            MovieHistoryKind::Deleted => FileEventKind::Deleted,
        };
        Self {
            kind,
            at: row.created_at.as_second(),
        }
    }
}

impl From<&EpisodeHistory> for FileEvent {
    fn from(row: &EpisodeHistory) -> Self {
        let kind = match row.kind {
            EpisodeHistoryKind::Grabbed => FileEventKind::Grabbed,
            EpisodeHistoryKind::Imported => FileEventKind::Imported,
            EpisodeHistoryKind::Upgraded => FileEventKind::Upgraded,
            EpisodeHistoryKind::Failed => FileEventKind::Failed,
            EpisodeHistoryKind::Deleted => FileEventKind::Deleted,
        };
        Self {
            kind,
            at: row.created_at.as_second(),
        }
    }
}

// `Imported`, unlike `Upgraded`, means the item held no file or the operator's pick replaced one it was no upgrade of, so a grab-driven import lands a fresh copy even where the deletion before it went unrecorded.
fn presence_start(events: &[FileEvent]) -> Option<i64> {
    let first_grab = events
        .iter()
        .filter(|event| matches!(event.kind, FileEventKind::Grabbed))
        .map(|event| event.at)
        .min();
    events
        .iter()
        .filter(|event| match event.kind {
            FileEventKind::Deleted => true,
            // An import with no `Grabbed` row at or before it — a library-scan adoption — took in a file that was already on disk, so it bounds nothing.
            FileEventKind::Imported => first_grab.is_some_and(|grab| grab <= event.at),
            FileEventKind::Grabbed | FileEventKind::Upgraded | FileEventKind::Failed => false,
        })
        .map(|event| event.at)
        .max()
}

// One disk file cannot be removed for one episode only, and a sibling that is not fully watched must keep its file.
fn apply_shared_file_guard(episodes: &mut [EpisodePlan]) {
    let planned: BTreeSet<i64> = episodes.iter().map(|plan| plan.episode_id).collect();
    for plan in episodes.iter_mut() {
        for file in &mut plan.files {
            file.deletable = file
                .backed_episodes
                .iter()
                .all(|episode_id| planned.contains(episode_id));
            if !file.deletable {
                tracing::info!(
                    series = %plan.series_title,
                    season = plan.season,
                    episode = plan.number,
                    path = %file.path,
                    "[cleanup] file shared with an unwatched episode; kept on disk"
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kept {
    Movie(i64),
    Episode(i64),
}

#[derive(Debug, Default)]
struct Executed {
    // Items that failed, joining the report's `skipped`.
    failures: u32,
    kept: BTreeSet<Kept>,
}

impl Executed {
    fn keep(&mut self, item: Kept) {
        self.failures += 1;
        self.kept.insert(item);
    }

    fn cleaned(&self, item: Kept) -> bool {
        !self.kept.contains(&item)
    }
}

async fn execute_plan(
    storage: &Storage,
    clients: &AdapterCache,
    library: &dyn LibraryPublisher,
    plan: &CleanupPlan,
) -> Executed {
    let mut executed = Executed::default();
    for movie in &plan.movies {
        match delete_movie(storage, movie).await {
            Ok(left) => {
                cider_search::remove_left_downloads(storage, clients, left);
                library.publish_library(LibraryChange::new(
                    MediaType::Movies,
                    LibraryChangeAction::Removed,
                    movie.movie_id,
                ));
            }
            Err(err) => {
                tracing::warn!(
                    movie_id = movie.movie_id,
                    title = %movie.title,
                    error = %err,
                    "[cleanup] movie delete failed; will retry next run"
                );
                executed.keep(Kept::Movie(movie.movie_id));
            }
        }
    }
    // File id -> whether this run removed it. A multi-episode file is deleted
    // once even though every backed episode's plan carries it, and a file a
    // failed episode did not remove keeps every later sibling sharing it.
    let mut removed: BTreeMap<i64, bool> = BTreeMap::new();
    let mut cleaned: BTreeSet<i64> = BTreeSet::new();
    for episode in &plan.episodes {
        if let Err(err) = clean_episode(storage, episode, &mut removed).await {
            tracing::warn!(
                series = %episode.series_title,
                season = episode.season,
                episode = episode.number,
                error = %err,
                "[cleanup] episode clean failed; will retry next run"
            );
            for file in episode.files.iter().filter(|file| file.deletable) {
                removed.entry(file.file_id).or_insert(false);
            }
            executed.keep(Kept::Episode(episode.episode_id));
        } else {
            cleaned.insert(episode.series_id);
        }
    }
    library_publisher::publish_changed(library, MediaType::Tv, &cleaned);
    executed
}

// Disk first, so a failed removal never leaves the library pointing at files it
// could not delete; the same guard as an operator's movie delete.
async fn delete_movie(storage: &Storage, movie: &MoviePlan) -> Result<LeftDownloads, PlanError> {
    let roots = storage.root_folders().paths_for(MediaType::Movies).await?;
    let paths = movie
        .files
        .iter()
        .map(|file| PathBuf::from(&file.path))
        .collect();
    cider_import::delete_from_library(TitleLevel::Movie, roots, paths)
        .await
        .map_err(|err| PlanError::File(err.to_string()))?;
    storage
        .movies()
        .delete(movie.movie_id)
        .await
        .map_err(PlanError::from)
}

async fn clean_episode(
    storage: &Storage,
    episode: &EpisodePlan,
    removed: &mut BTreeMap<i64, bool>,
) -> Result<(), PlanError> {
    // A shared file an earlier episode failed to remove fails this clean too, so
    // it is never reported cleaned while still on disk.
    let to_remove = episode
        .files
        .iter()
        .filter(|file| file.deletable)
        .filter_map(|file| match removed.get(&file.file_id) {
            Some(true) => None,
            Some(false) => Some(Err(PlanError::File(format!(
                "a sibling episode's failed clean left shared file {} on disk or recorded",
                file.path
            )))),
            None => Some(Ok(file)),
        })
        .collect::<Result<Vec<&PlannedEpisodeFile>, PlanError>>()?;
    // One guard call before any change, so a refused file leaves the episode as
    // it was; the unmonitor follows only once the files are gone.
    cider_import::delete_from_library(
        TitleLevel::Series,
        storage.root_folders().paths_for(MediaType::Tv).await?,
        to_remove
            .iter()
            .map(|file| PathBuf::from(&file.path))
            .collect(),
    )
    .await
    .map_err(|err| PlanError::File(err.to_string()))?;
    if episode.monitored {
        storage
            .episodes()
            .set_monitored(episode.episode_id, false)
            .await?;
    }
    let now = Timestamp::now();
    for file in to_remove {
        let history: Vec<NewEpisodeHistory> = file
            .backed_episodes
            .iter()
            .map(|&backed_episode| NewEpisodeHistory {
                episode_id: backed_episode,
                kind: EpisodeHistoryKind::Deleted,
                release_title: Some(REMOVED_AFTER_WATCHING.to_owned()),
                quality: file.quality,
                error: None,
                created_at: now,
                grab_id: None,
            })
            .collect();
        let recorded = storage
            .episode_files()
            .delete_recorded(file.file_id, &file.path, file.grab_id, &history, None)
            .await?;
        if !recorded {
            tracing::info!(
                path = %file.path,
                "[cleanup] file row already removed; nothing recorded"
            );
        }
        removed.insert(file.file_id, true);
    }
    Ok(())
}

// An executed run lists only the movies and episodes it cleaned; the activity timeline reads the movies as cleanup's movie deletes.
fn plan_report(
    plan: &CleanupPlan,
    executed: &Executed,
    accounts: Vec<CleanupAccount>,
) -> CleanupReport {
    CleanupReport {
        movies: plan
            .movies
            .iter()
            .filter(|movie| executed.cleaned(Kept::Movie(movie.movie_id)))
            .map(|movie| CleanupMovie {
                movie_id: movie.movie_id,
                title: movie.title.clone(),
                bytes: movie.files.iter().map(|file| file.bytes).sum(),
            })
            .collect(),
        episodes: plan
            .episodes
            .iter()
            .filter(|episode| executed.cleaned(Kept::Episode(episode.episode_id)))
            .map(|episode| CleanupEpisode {
                series_id: episode.series_id,
                series_title: episode.series_title.clone(),
                season: episode.season,
                episode: episode.number,
                file_deleted: episode.files.iter().any(|file| file.deletable),
                bytes: episode
                    .files
                    .iter()
                    .filter(|file| file.deletable)
                    .map(|file| file.bytes)
                    .sum(),
            })
            .collect(),
        accounts,
        skipped: plan.skipped + executed.failures,
        reason: None,
    }
}

fn aborted_report(accounts: Vec<CleanupAccount>, failure: RunFailure) -> CleanupReport {
    CleanupReport {
        movies: Vec::new(),
        episodes: Vec::new(),
        accounts,
        skipped: 0,
        reason: Some(failure.to_string()),
    }
}

fn report_date(now: Timestamp) -> String {
    now.strftime("%Y-%m-%d").to_string()
}

fn report_to_event(date: String, mode: &str, report: &CleanupReport) -> Event {
    Event::MediaCleaned(MediaCleaned {
        date,
        mode: mode.to_owned(),
        movies: report
            .movies
            .iter()
            .map(|movie| CleanedMovie {
                movie_id: movie.movie_id,
                title: movie.title.clone(),
                bytes: movie.bytes,
            })
            .collect(),
        episodes: report
            .episodes
            .iter()
            .map(|episode| CleanedEpisode {
                series_id: episode.series_id,
                series_title: episode.series_title.clone(),
                season: episode.season,
                episode: episode.episode,
                file_deleted: episode.file_deleted,
                bytes: episode.bytes,
            })
            .collect(),
        skipped: report.skipped,
        reason: report.reason.clone(),
    })
}

// Cleanup outcomes are already logged, and a full queue must not fail the run.
fn publish(event_bus: &EventBus, event: Event) {
    if let Err(err) = event_bus.publish(event) {
        tracing::warn!(error = ?err, "[cleanup] event publish failed");
    }
}

#[derive(Debug, thiserror::Error)]
enum PlanError {
    #[error("plex: {0}")]
    Plex(#[from] PlexError),
    #[error("storage: {0}")]
    Storage(#[from] cider_storage::StorageError),
    #[error("file: {0}")]
    File(String),
}

/// The watched-media cleanup: scheduled runs and runs started by hand, one at a
/// time across every clone, and the Plex accounts for the watcher-rule picker.
#[derive(Clone)]
pub struct CleanupEngine {
    storage: Storage,
    clients: AdapterCache,
    event_bus: Arc<EventBus>,
    library: Arc<dyn LibraryPublisher>,
    plex: Option<Arc<PlexClient>>,
    // Held by a run from before it reads the policy until it has ended.
    turn: Arc<Mutex<()>>,
    manual: Arc<std::sync::Mutex<ManualCleanupRun>>,
}

impl CleanupEngine {
    /// Each call fails closed while Plex is unconfigured.
    #[must_use]
    pub fn new(
        storage: Storage,
        clients: AdapterCache,
        event_bus: Arc<EventBus>,
        library: Arc<dyn LibraryPublisher>,
        plex: Option<Arc<PlexClient>>,
    ) -> Self {
        Self {
            storage,
            clients,
            event_bus,
            library,
            plex,
            turn: Arc::default(),
            manual: Arc::default(),
        }
    }

    async fn fire(&self) {
        let _turn = self.turn.lock().await;
        let settings = match self.storage.cleanup_settings().get().await {
            Ok(settings) => settings,
            Err(err) => {
                tracing::warn!(error = %err, "[cleanup] settings read failed at fire time; skipped");
                return;
            }
        };
        if !settings.enabled {
            return;
        }
        let Some(plex) = &self.plex else {
            tracing::error!(
                "cleanup enabled but no Plex server is set in Settings; nothing cleaned"
            );
            return;
        };
        // A report that was not saved is logged, and nobody else waits for this one.
        self.run(plex, &resolve_policy(&settings, None)).await.ok();
    }

    async fn run(&self, plex: &PlexClient, policy: &CleanupPolicy) -> Result<(), ReportUnsaved> {
        run_once(
            &self.storage,
            &self.clients,
            &self.event_bus,
            &*self.library,
            plex,
            policy,
        )
        .await
    }

    fn manual(&self) -> MutexGuard<'_, ManualCleanupRun> {
        self.manual.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // The turn goes with the state, so a run read as ended never refuses the next.
    fn end_manual(
        &self,
        mode: CleanupRunMode,
        ended: Result<(), ReportUnsaved>,
        turn: OwnedMutexGuard<()>,
    ) {
        let ended = match ended {
            Ok(()) => ManualCleanupRun::Idle,
            Err(unsaved) => ManualCleanupRun::Unsaved {
                mode,
                ended_at: Timestamp::now().as_second(),
                message: unsaved.to_string(),
            },
        };
        let mut manual = self.manual();
        *manual = ended;
        drop(turn);
        drop(manual);
    }
}

#[async_trait]
impl CleanupPort for CleanupEngine {
    async fn plex_accounts(&self) -> Result<Vec<CleanupAccount>, CleanupError> {
        let plex = self.plex.as_ref().ok_or(CleanupError::NotConfigured)?;
        let accounts = plex
            .accounts()
            .await
            .map_err(|err| CleanupError::Failed(err.to_string()))?;
        Ok(accounts
            .into_iter()
            .map(|account| CleanupAccount {
                id: account.id,
                name: account.name,
            })
            .collect())
    }

    async fn start_run(&self, mode: CleanupRunMode) -> Result<ManualCleanupRun, CleanupError> {
        let plex = self.plex.clone().ok_or(CleanupError::NotConfigured)?;
        let turn = Arc::clone(&self.turn)
            .try_lock_owned()
            .map_err(|_held| CleanupError::AlreadyRunning)?;
        let settings = self
            .storage
            .cleanup_settings()
            .get()
            .await
            .map_err(|err| CleanupError::Failed(err.to_string()))?;
        // The master switch also gates the manual destructive path; a report
        // run stays allowed so the operator can preview before enabling.
        let report_only = matches!(mode, CleanupRunMode::Report);
        if !report_only && !settings.enabled {
            return Err(CleanupError::Disabled);
        }
        let policy = resolve_policy(&settings, Some(report_only));
        let started = ManualCleanupRun::Running {
            mode,
            since: Timestamp::now().as_second(),
        };
        *self.manual() = started.clone();
        let engine = self.clone();
        tokio::spawn(
            async move {
                let ended = engine.run(&plex, &policy).await;
                engine.end_manual(mode, ended, turn);
            }
            .in_current_span(),
        );
        Ok(started)
    }

    fn manual_run(&self) -> ManualCleanupRun {
        self.manual().clone()
    }
}

#[cfg(test)]
mod tests;
