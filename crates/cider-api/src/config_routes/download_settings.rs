//! The `/api/download-settings` admin surface — the download-handling policy.

use axum::Json;
use axum::extract::State;
use axum::routing::{get, post};
use cider_common::api::{AppJson, AppQuery};
use cider_common::error::CiderError;
use cider_storage::{
    ActivitySubject, ActivitySubjectKind, DownloadSettings, DownloadSettingsUpdate, Storage,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::operator_routes::OperatorRoutes;

const ROUTE_DOWNLOAD_SETTINGS: &str = "/api/download-settings";
const ROUTE_APPLY_CUTOFF: &str = "/api/download-settings/apply-cutoff";

/// The download policy as the UI reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DownloadSettingsView {
    /// Whether a movie, episode or album a grab's import brings to its quality
    /// profile's cutoff is unmonitored. A file of it found gone from disk outside
    /// cider brings it back; one the operator or cleanup deletes leaves it
    /// unmonitored.
    pub unmonitor_at_cutoff: bool,
    /// Last write time, Unix seconds, or `None` when never edited.
    pub updated_at: Option<i64>,
}

/// The `PUT /api/download-settings` body. `deny_unknown_fields` so a stray key
/// is a 400, not a silently-dropped field.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDownloadSettingsRequest {
    /// Unmonitor what a grab's import brings to its quality profile's cutoff.
    pub unmonitor_at_cutoff: bool,
}

/// The `?dry_run=` query on the apply-cutoff action. `deny_unknown_fields`
/// so a misspelt dry run is a 400, never an apply.
#[derive(Debug, Clone, Copy, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ApplyCutoffParams {
    /// `true` counts what would be unmonitored and changes nothing; absent or
    /// `false` unmonitors it.
    #[serde(default)]
    pub dry_run: bool,
}

/// What applying the cutoff to the existing library unmonitored, or on a dry
/// run would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ApplyCutoffView {
    /// The id each unmonitored item's activity event carries, by which
    /// `examples/sql/undo-cutoff-sweep.sql` undoes the sweep; `None` on a dry
    /// run.
    pub sweep_id: Option<String>,
    /// Movies unmonitored, or on a dry run that would be.
    pub movies: usize,
    /// Episodes unmonitored, or on a dry run that would be.
    pub episodes: usize,
    /// Seasons of ended series, each with every episode at the cutoff,
    /// unmonitored, or on a dry run that would be.
    pub seasons: usize,
    /// Albums, each with every wanted track at the cutoff, unmonitored, or on
    /// a dry run that would be.
    pub albums: usize,
}

fn to_apply_view(sweep_id: Option<String>, subjects: &[ActivitySubject]) -> ApplyCutoffView {
    let count = |kind| {
        subjects
            .iter()
            .filter(|subject| subject.kind() == kind)
            .count()
    };
    ApplyCutoffView {
        sweep_id,
        movies: count(ActivitySubjectKind::Movie),
        episodes: count(ActivitySubjectKind::Episode),
        seasons: count(ActivitySubjectKind::Season),
        albums: count(ActivitySubjectKind::Album),
    }
}

fn to_view(settings: &DownloadSettings) -> DownloadSettingsView {
    DownloadSettingsView {
        unmonitor_at_cutoff: settings.unmonitor_at_cutoff,
        updated_at: settings.updated_at,
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_DOWNLOAD_SETTINGS,
            get(get_download_settings).put(update_download_settings),
        )
        .route(ROUTE_APPLY_CUTOFF, post(apply_cutoff))
}

/// Read the download policy.
#[utoipa::path(
    get, path = "/api/download-settings", tag = "download-settings",
    responses((status = 200, description = "The current download policy", body = DownloadSettingsView)),
    security(("api_key" = []))
)]
pub async fn get_download_settings(
    State(storage): State<Storage>,
) -> Result<Json<DownloadSettingsView>, CiderError> {
    let settings = storage.download_settings().get().await?;
    Ok(Json(to_view(&settings)))
}

/// Overwrite the download policy. The import loops re-read it each tick, so
/// changes apply without a restart.
#[utoipa::path(
    put, path = "/api/download-settings", tag = "download-settings",
    request_body = UpdateDownloadSettingsRequest,
    responses(
        (status = 200, description = "The stored policy", body = DownloadSettingsView),
        (status = 400, description = "A field failed validation"),
    ),
    security(("api_key" = []))
)]
pub async fn update_download_settings(
    State(storage): State<Storage>,
    body: AppJson<UpdateDownloadSettingsRequest>,
) -> Result<Json<DownloadSettingsView>, CiderError> {
    let request = body.into_inner();
    let update = DownloadSettingsUpdate {
        unmonitor_at_cutoff: request.unmonitor_at_cutoff,
    };
    let stored = storage
        .download_settings()
        .put(&update, Timestamp::now().as_second())
        .await?;
    Ok(Json(to_view(&stored)))
}

/// Apply `unmonitor_at_cutoff` to the existing library.
///
/// Unmonitors every monitored movie, episode, ended series' season and album
/// already at its quality profile's cutoff, by the rule the import loops apply
/// after a grab, recording one `auto_unmonitored` activity event (reason
/// `cutoff_sweep`, the sweep id in `detail`) per item in one transaction.
/// `?dry_run=true` returns the same counts and changes nothing.
///
/// Refused (409) while the switch is off.
#[utoipa::path(
    post, path = "/api/download-settings/apply-cutoff", tag = "download-settings",
    params(ApplyCutoffParams),
    responses(
        (status = 200, description = "What was unmonitored, or on a dry run would be", body = ApplyCutoffView),
        (status = 409, description = "The switch is off"),
    ),
    security(("api_key" = []))
)]
pub async fn apply_cutoff(
    State(storage): State<Storage>,
    params: AppQuery<ApplyCutoffParams>,
) -> Result<Json<ApplyCutoffView>, CiderError> {
    let params = params.into_inner();
    let settings = storage.download_settings().get().await?;
    if !settings.unmonitor_at_cutoff {
        return Err(CiderError::Conflict(
            "turn on \"Unmonitor once the upgrade cutoff is reached\" first".to_owned(),
        ));
    }
    let at_cutoff = storage.cutoff().library().await?;
    if params.dry_run {
        return Ok(Json(to_apply_view(None, &at_cutoff)));
    }
    let sweep = storage
        .activity_events()
        .cutoff_sweep(&at_cutoff, Timestamp::now())
        .await?;
    Ok(Json(to_apply_view(
        Some(sweep.sweep_id),
        &sweep.unmonitored,
    )))
}
