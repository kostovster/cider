//! The `/api/cleanup` admin surface — the watched-media cleanup policy, its run
//! reports, and the run-now / account-discovery actions.
//!
//! Running a sweep and listing the live Plex accounts need the Plex client, which the
//! API may not name, so those two actions route through the
//! [`CleanupPort`] the composition root implements.

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_core::WatchQuorumRule;
use cider_storage::{CleanupSettings, CleanupSettingsUpdate, Storage, WatchAccount};
use jiff::{Timestamp, civil};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use crate::config_routes::settings;
use crate::operator_routes::OperatorRoutes;

const ROUTE_CLEANUP: &str = "/api/cleanup";
const ROUTE_CLEANUP_RUNS: &str = "/api/cleanup/runs";
const ROUTE_CLEANUP_RUN: &str = "/api/cleanup/run";
const ROUTE_CLEANUP_ACCOUNTS: &str = "/api/cleanup/accounts";

const CADENCE_DAILY: &str = "daily";
const CADENCE_WEEKLY: &str = "weekly";
const SUPPORTED_CADENCES: &[&str] = &[CADENCE_DAILY, CADENCE_WEEKLY];

const MODE_REPORT: &str = "report";
const MODE_EXECUTE: &str = "execute";

const PLEX_NOT_CONNECTED: &str = "Watched-media cleanup needs a Plex server. \
                                  Connect one under Settings → Media servers.";
const ALREADY_RUNNING: &str = "A cleanup is already running. Try again once it has ended.";

/// One Plex account, as the watcher-rule picker and run reports carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanupAccount {
    /// Plex-local account id.
    pub id: i64,
    /// Display name.
    pub name: String,
}

impl From<WatchAccount> for CleanupAccount {
    fn from(account: WatchAccount) -> Self {
        Self {
            id: account.id,
            name: account.name,
        }
    }
}

/// The Plex accounts a stored cleanup policy counts watches from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchAccounts<'accounts>(&'accounts [WatchAccount]);

impl<'accounts> WatchAccounts<'accounts> {
    /// The accounts a policy stores.
    #[must_use]
    pub const fn of(accounts: &'accounts [WatchAccount]) -> Self {
        Self(accounts)
    }

    /// How many of them must have watched an item before cleanup deletes it
    /// under `rule`; an account listed twice counts once.
    #[must_use]
    pub fn quorum(&self, rule: WatchQuorumRule) -> u64 {
        rule.quorum(self.ids().len())
    }

    /// The distinct account ids among them.
    #[must_use]
    pub fn ids(&self) -> BTreeSet<i64> {
        self.0.iter().map(|account| account.id).collect()
    }
}

/// One movie a run removed (or would remove).
// The activity timeline reads `movie_id` and `title` from persisted execute
// reports in SQL (`cider_storage::repo::activity`): renaming either breaks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanupMovie {
    /// The library row id.
    pub movie_id: i64,
    /// Display title.
    pub title: String,
    /// Total bytes of the files removed (or that would be).
    pub bytes: u64,
}

/// One episode a run cleaned (or would clean).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanupEpisode {
    /// The owning series' library row id.
    pub series_id: i64,
    /// The owning series' display title.
    pub series_title: String,
    /// Season number.
    pub season: u16,
    /// Episode number within the season.
    pub episode: u16,
    /// Whether the file was (or would be) removed — `false` when a shared
    /// multi-episode file backs an episode outside the eligible set.
    pub file_deleted: bool,
    /// Total bytes removed (or that would be).
    pub bytes: u64,
}

/// The outcome of one cleanup run.
///
/// What was (or would be) cleaned, the accounts the sweep saw, and any abort
/// reason. Persisted per run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CleanupReport {
    /// Movies removed (or planned).
    pub movies: Vec<CleanupMovie>,
    /// Episodes cleaned (or planned).
    pub episodes: Vec<CleanupEpisode>,
    /// Every Plex account the sweep discovered (the watcher-rule picker reads
    /// this to list who exists), empty on an aborted sweep.
    pub accounts: Vec<CleanupAccount>,
    /// Eligible watch groups skipped because they did not resolve safely.
    pub skipped: u32,
    /// Why the run stopped with nothing planned, as one sentence for the
    /// operator, else `None`.
    pub reason: Option<String>,
}

/// One persisted run — a report plus its row id, time, and mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CleanupRunView {
    /// Surrogate row id.
    pub id: i64,
    /// Run time, Unix seconds.
    pub ran_at: i64,
    /// `report` or `execute`.
    pub mode: String,
    /// The run's report.
    pub report: CleanupReport,
}

/// Whether a run only reports or deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupRunMode {
    /// Plans and touches nothing.
    Report,
    /// Deletes what it plans.
    Execute,
}

/// Where the latest cleanup run started by hand stands; a restart of cider
/// forgets it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ManualCleanupRun {
    /// None was started, or the latest one ended and is among the recorded runs.
    #[default]
    Idle,
    /// It is still running.
    Running {
        /// Whether it deletes.
        mode: CleanupRunMode,
        /// When it started, Unix seconds.
        since: i64,
    },
    /// It ended, and its report is not among the recorded runs.
    Unsaved {
        /// Whether it was to delete.
        mode: CleanupRunMode,
        /// When it ended, Unix seconds.
        ended_at: i64,
        /// Why, as one sentence for the operator.
        message: String,
    },
}

/// The cleanup policy as the UI reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CleanupSettingsView {
    /// Master switch.
    pub enabled: bool,
    /// Report-only vs execute.
    pub report_only: bool,
    /// `daily` or `weekly`.
    pub cadence: String,
    /// Local fire time, `HH:MM`.
    pub schedule_time: String,
    /// Weekday (0 = Monday … 6 = Sunday) for a weekly cadence; `None` otherwise.
    pub weekday: Option<u8>,
    /// Safety margin in hours.
    pub margin_hours: u32,
    /// The accounts that count toward the quorum (the checked ones).
    pub watch_accounts: Vec<CleanupAccount>,
    /// The operator's rule for how many of those accounts must have watched.
    pub watch_quorum_rule: QuorumRuleView,
    /// How many of those accounts must have watched an item before cleanup
    /// deletes it, by that rule.
    #[schema(minimum = 1)]
    pub watch_quorum: u64,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/cleanup` body. `deny_unknown_fields` so a stray key is a 400,
/// not a silently-dropped field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCleanupSettingsRequest {
    /// Master switch.
    pub enabled: bool,
    /// Report-only vs execute.
    pub report_only: bool,
    /// `daily` or `weekly`.
    pub cadence: String,
    /// Local fire time, `HH:MM`.
    pub schedule_time: String,
    /// Weekday (0 = Monday … 6 = Sunday); required for `weekly`, ignored for
    /// `daily`.
    #[serde(default)]
    pub weekday: Option<u8>,
    /// Safety margin in hours (≥ 1). Zero is rejected — it would delete the
    /// moment the watch quorum flips.
    #[schema(minimum = 1)]
    pub margin_hours: u32,
    /// The accounts that count toward the quorum.
    pub watch_accounts: Vec<CleanupAccount>,
    /// How many of those accounts must have watched an item.
    pub watch_quorum_rule: QuorumRuleView,
}

/// How many of the ticked accounts must have watched an item before cleanup
/// deletes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuorumRuleView {
    /// Half of them, rounded up, never fewer than two unless only one is ticked.
    Half,
    /// Any two of them, or the one when only one is ticked.
    AnyTwo,
}

impl From<WatchQuorumRule> for QuorumRuleView {
    fn from(rule: WatchQuorumRule) -> Self {
        match rule {
            WatchQuorumRule::AtLeastHalf => Self::Half,
            WatchQuorumRule::AnyTwo => Self::AnyTwo,
        }
    }
}

/// The `?mode=` query on the run-now action.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RunParams {
    /// `report` (default) or `execute`.
    #[serde(default)]
    pub mode: Option<String>,
}

/// A cleanup-action failure surfaced by the [`CleanupPort`].
#[derive(Debug)]
pub enum CleanupError {
    /// Plex is not configured, so there is no history to sweep and no accounts
    /// to list.
    NotConfigured,
    /// An execute run was requested while the stored policy is disabled — the
    /// master switch also gates the manual destructive path (report runs stay
    /// allowed so the operator can preview before enabling).
    Disabled,
    /// Another run, a scheduled one included, has not ended yet.
    AlreadyRunning,
    /// The stored policy or the account list could not be read.
    Failed(String),
}

impl From<CleanupError> for CiderError {
    fn from(err: CleanupError) -> Self {
        match err {
            CleanupError::NotConfigured => Self::Conflict(PLEX_NOT_CONNECTED.to_owned()),
            CleanupError::Disabled => Self::Conflict(
                "cleanup is disabled; enable the policy before an execute run".to_owned(),
            ),
            CleanupError::AlreadyRunning => Self::Conflict(ALREADY_RUNNING.to_owned()),
            CleanupError::Failed(reason) => Self::Internal(reason),
        }
    }
}

/// The cleanup actions that need the Plex client — run-now and account
/// discovery.
#[async_trait]
pub trait CleanupPort: Send + Sync {
    /// List the current server-local Plex accounts (for the watcher-rule
    /// picker).
    ///
    /// # Errors
    /// [`CleanupError::NotConfigured`] when Plex is unconfigured, or
    /// [`CleanupError::Failed`] on a fetch failure.
    async fn plex_accounts(&self) -> Result<Vec<CleanupAccount>, CleanupError>;

    /// Start one sweep under the stored policy, overriding only the mode, and
    /// return it as [`ManualCleanupRun::Running`]; it goes on whatever happens
    /// to the caller.
    ///
    /// # Errors
    /// Nothing starts without Plex, while any run lasts, on an execute run
    /// against a disabled policy, or when the policy cannot be read.
    async fn start_run(&self, mode: CleanupRunMode) -> Result<ManualCleanupRun, CleanupError>;

    /// Where the latest run started by hand stands.
    fn manual_run(&self) -> ManualCleanupRun;
}

/// A [`CleanupPort`] that reports Plex as unconfigured for every action.
#[derive(Debug, Clone, Copy)]
pub struct NullCleanup;

#[async_trait]
impl CleanupPort for NullCleanup {
    async fn plex_accounts(&self) -> Result<Vec<CleanupAccount>, CleanupError> {
        Err(CleanupError::NotConfigured)
    }

    async fn start_run(&self, _mode: CleanupRunMode) -> Result<ManualCleanupRun, CleanupError> {
        Err(CleanupError::NotConfigured)
    }

    fn manual_run(&self) -> ManualCleanupRun {
        ManualCleanupRun::Idle
    }
}

fn parse_mode(mode: Option<&str>) -> Result<CleanupRunMode, CiderError> {
    match mode {
        None | Some(MODE_REPORT) => Ok(CleanupRunMode::Report),
        Some(MODE_EXECUTE) => Ok(CleanupRunMode::Execute),
        Some(other) => Err(CiderError::BadRequest(format!(
            "mode must be one of {MODE_REPORT}, {MODE_EXECUTE}; got `{other}`"
        ))),
    }
}

fn validate_cadence(cadence: &str) -> Result<(), CiderError> {
    if SUPPORTED_CADENCES.contains(&cadence) {
        Ok(())
    } else {
        Err(CiderError::BadRequest(format!(
            "cadence must be one of {}; got `{cadence}`",
            SUPPORTED_CADENCES.join(", ")
        )))
    }
}

fn validate_update(request: &UpdateCleanupSettingsRequest) -> Result<(), CiderError> {
    settings::validate_cleanup_margin(request.margin_hours)?;
    validate_cadence(&request.cadence)?;
    civil::Time::strptime("%H:%M", request.schedule_time.trim()).map_err(|_err| {
        CiderError::BadRequest(format!(
            "schedule_time must be HH:MM; got `{}`",
            request.schedule_time
        ))
    })?;
    if request.cadence == CADENCE_WEEKLY {
        match request.weekday {
            Some(day) if day <= 6 => {}
            Some(day) => {
                return Err(CiderError::BadRequest(format!(
                    "weekday must be 0 (Monday) through 6 (Sunday); got `{day}`"
                )));
            }
            None => {
                return Err(CiderError::BadRequest(
                    "weekday is required for a weekly cadence".to_owned(),
                ));
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for account in &request.watch_accounts {
        if !seen.insert(account.id) {
            return Err(CiderError::BadRequest(format!(
                "watch_accounts contains account id {} more than once",
                account.id
            )));
        }
    }
    Ok(())
}

fn to_view(settings: CleanupSettings) -> CleanupSettingsView {
    CleanupSettingsView {
        enabled: settings.enabled,
        report_only: settings.report_only,
        cadence: settings.cadence,
        schedule_time: settings.schedule_time,
        weekday: settings.weekday.map(|day| u8::try_from(day).unwrap_or(0)),
        margin_hours: settings::effective_cleanup_margin_hours(settings.margin_hours),
        watch_quorum: WatchAccounts::of(&settings.watch_accounts)
            .quorum(settings.watch_quorum_rule),
        watch_accounts: settings
            .watch_accounts
            .into_iter()
            .map(CleanupAccount::from)
            .collect(),
        watch_quorum_rule: settings.watch_quorum_rule.into(),
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_CLEANUP,
            get(get_cleanup_settings).put(update_cleanup_settings),
        )
        .route(ROUTE_CLEANUP_RUNS, get(list_cleanup_runs))
        .route(ROUTE_CLEANUP_RUN, get(get_cleanup_run).post(run_cleanup))
        .route(ROUTE_CLEANUP_ACCOUNTS, get(list_cleanup_accounts))
}

/// Read the cleanup policy.
#[utoipa::path(
    get, path = "/api/cleanup", tag = "cleanup",
    responses((status = 200, description = "The current cleanup policy", body = CleanupSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_cleanup_settings(
    State(storage): State<Storage>,
) -> Result<Json<CleanupSettingsView>, CiderError> {
    let settings = storage.cleanup_settings().get().await?;
    Ok(Json(to_view(settings)))
}

/// Overwrite the cleanup policy. The daily job re-reads it each firing, so
/// changes apply without a restart.
#[utoipa::path(
    put, path = "/api/cleanup", tag = "cleanup",
    request_body = UpdateCleanupSettingsRequest,
    responses(
        (status = 200, description = "The stored policy", body = CleanupSettingsView),
        (status = 400, description = "A field failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_cleanup_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateCleanupSettingsRequest>,
) -> Result<Json<CleanupSettingsView>, CiderError> {
    let request = body.into_inner();
    validate_update(&request)?;
    let update = CleanupSettingsUpdate {
        enabled: request.enabled,
        report_only: request.report_only,
        cadence: request.cadence,
        schedule_time: request.schedule_time.trim().to_owned(),
        weekday: request.weekday.map(i64::from),
        margin_hours: i64::from(request.margin_hours),
        watch_accounts: request
            .watch_accounts
            .into_iter()
            .map(WatchAccount::from)
            .collect(),
        watch_quorum_rule: request.watch_quorum_rule.into(),
    };
    let stored = storage
        .cleanup_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(stored)))
}

/// List the most recent run reports, newest first.
#[utoipa::path(
    get, path = "/api/cleanup/runs", tag = "cleanup",
    responses((status = 200, description = "The recent run reports", body = [CleanupRunView])),
    security(("api_key" = []))
)]
pub async fn list_cleanup_runs(
    State(storage): State<Storage>,
) -> Result<Json<Vec<CleanupRunView>>, CiderError> {
    let rows = storage
        .cleanup_runs()
        .recent(cider_storage::CleanupRunRepo::KEEP)
        .await?;
    let runs = rows
        .into_iter()
        .map(|row| {
            let report: CleanupReport = serde_json::from_str(&row.report).map_err(|err| {
                CiderError::Internal(format!("stored cleanup report is not valid JSON: {err}"))
            })?;
            Ok(CleanupRunView {
                id: row.id,
                ran_at: row.ran_at,
                mode: row.mode,
                report,
            })
        })
        .collect::<Result<Vec<_>, CiderError>>()?;
    Ok(Json(runs))
}

/// Start a cleanup sweep. `?mode=report` (default) plans without touching
/// anything; `?mode=execute` actually cleans. The run outlasts the request; its
/// report joins `GET /api/cleanup/runs` once it ends.
#[utoipa::path(
    post, path = "/api/cleanup/run", tag = "cleanup",
    params(RunParams),
    responses(
        (status = 202, description = "The run started; follow it with GET on this path", body = ManualCleanupRun),
        (status = 400, description = "Unsupported mode"),
        (status = 409, description = "Plex is not connected, a cleanup is already running, or execute requested while the policy is disabled"),
    ),
    security(("api_key" = []))
)]
pub async fn run_cleanup(
    State(cleanup): State<Arc<dyn CleanupPort>>,
    params: AppQuery<RunParams>,
) -> Result<(StatusCode, Json<ManualCleanupRun>), CiderError> {
    let mode = parse_mode(params.into_inner().mode.as_deref())?;
    let started = cleanup.start_run(mode).await?;
    Ok((StatusCode::ACCEPTED, Json(started)))
}

/// Read where the latest cleanup run started by hand stands.
#[utoipa::path(
    get, path = "/api/cleanup/run", tag = "cleanup",
    responses((status = 200, description = "Idle, running or unsaved", body = ManualCleanupRun)),
    security(("api_key" = []))
)]
// allow-reason: axum handlers must be async even when the body is sync.
#[allow(clippy::unused_async)]
pub async fn get_cleanup_run(
    State(cleanup): State<Arc<dyn CleanupPort>>,
) -> Json<ManualCleanupRun> {
    Json(cleanup.manual_run())
}

/// List the current Plex accounts for the watcher-rule picker.
#[utoipa::path(
    get, path = "/api/cleanup/accounts", tag = "cleanup",
    responses(
        (status = 200, description = "The current Plex accounts", body = [CleanupAccount]),
        (status = 409, description = "Plex is not connected"),
    ),
    security(("api_key" = []))
)]
pub async fn list_cleanup_accounts(
    State(cleanup): State<Arc<dyn CleanupPort>>,
) -> Result<Json<Vec<CleanupAccount>>, CiderError> {
    let accounts = cleanup.plex_accounts().await?;
    Ok(Json(accounts))
}

impl From<CleanupAccount> for WatchAccount {
    fn from(account: CleanupAccount) -> Self {
        Self {
            id: account.id,
            name: account.name,
        }
    }
}

impl From<QuorumRuleView> for WatchQuorumRule {
    fn from(rule: QuorumRuleView) -> Self {
        match rule {
            QuorumRuleView::Half => Self::AtLeastHalf,
            QuorumRuleView::AnyTwo => Self::AnyTwo,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use cider_core::WatchQuorumRule;
    use cider_storage::WatchAccount;

    use super::{
        CleanupAccount, QuorumRuleView, UpdateCleanupSettingsRequest, WatchAccounts,
        validate_update,
    };

    fn base() -> UpdateCleanupSettingsRequest {
        UpdateCleanupSettingsRequest {
            enabled: true,
            report_only: false,
            cadence: "daily".to_owned(),
            schedule_time: "05:00".to_owned(),
            weekday: None,
            margin_hours: 48,
            watch_accounts: vec![CleanupAccount {
                id: 1,
                name: "a".to_owned(),
            }],
            watch_quorum_rule: QuorumRuleView::Half,
        }
    }

    #[test]
    fn accepts_a_valid_daily_policy() {
        assert!(validate_update(&base()).is_ok());
    }

    #[test]
    fn rejects_a_zero_margin() {
        let zero_margin = UpdateCleanupSettingsRequest {
            margin_hours: 0,
            ..base()
        };
        assert!(
            validate_update(&zero_margin).is_err(),
            "a zero safety margin must be rejected at the write boundary",
        );
    }

    #[test]
    fn the_schedule_time_is_hours_and_minutes() {
        assert_eq!(
            [true, true, true, true, true, false, false, false, false],
            [
                "05:00", "5:00", "05:7", "5:7", " 05:00 ", "24:00", "05:00:00", "5am", "0500",
            ]
            .map(|time| {
                validate_update(&UpdateCleanupSettingsRequest {
                    schedule_time: time.to_owned(),
                    ..base()
                })
                .is_ok()
            }),
        );
    }

    #[test]
    fn rejects_bad_cadence_time_and_weekday() {
        let bad_cadence = UpdateCleanupSettingsRequest {
            cadence: "hourly".to_owned(),
            ..base()
        };
        assert!(validate_update(&bad_cadence).is_err());
        let bad_time = UpdateCleanupSettingsRequest {
            schedule_time: "5am".to_owned(),
            ..base()
        };
        assert!(validate_update(&bad_time).is_err());
        let weekly_no_day = UpdateCleanupSettingsRequest {
            cadence: "weekly".to_owned(),
            weekday: None,
            ..base()
        };
        assert!(validate_update(&weekly_no_day).is_err());
        let weekly_bad_day = UpdateCleanupSettingsRequest {
            cadence: "weekly".to_owned(),
            weekday: Some(7),
            ..base()
        };
        assert!(validate_update(&weekly_bad_day).is_err());
    }

    #[test]
    fn rejects_duplicate_accounts() {
        let dup = UpdateCleanupSettingsRequest {
            watch_accounts: vec![
                CleanupAccount {
                    id: 1,
                    name: "a".to_owned(),
                },
                CleanupAccount {
                    id: 1,
                    name: "b".to_owned(),
                },
            ],
            ..base()
        };
        assert!(validate_update(&dup).is_err());
    }

    #[test]
    fn a_stored_account_listed_twice_counts_once_toward_the_quorum() {
        let account = WatchAccount {
            id: 1,
            name: "a".to_owned(),
        };
        let stored = [account.clone(), account];
        let watch = WatchAccounts::of(&stored);
        assert_eq!(
            (1, BTreeSet::from([1])),
            (watch.quorum(WatchQuorumRule::AtLeastHalf), watch.ids()),
            "one account stored twice is one account: a quorum of one, not two",
        );
    }
}
