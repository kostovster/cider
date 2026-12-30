//! The operator's config routes, one module per resource.
//!
//! Secrets live only on the write path: a response view says whether one is
//! stored, never its value.

pub mod browse_settings;
pub mod cleanup;
pub mod download_clients;
pub mod download_settings;
pub mod indexer_settings;
pub mod indexers;
pub mod jellyfin_settings;
pub mod library_scan;
pub mod library_settings;
pub mod metadata_settings;
pub mod plex_settings;
pub mod quality_profiles;
pub mod reconcile_settings;
pub mod root_folders;
pub mod security_status;
pub mod settings;
pub mod setup_status;
mod slskd;
pub mod subtitle_settings;
pub mod view;
pub mod webhooks;
pub mod webhooks_settings;

use axum::Json;
use axum::http::StatusCode;
use cider_search::{ClientProbe, IndexerProbe, ProbeOutcome};
#[cfg(test)]
use futures_util::FutureExt as _;

use crate::config_routes::view::{ProbeResult, ProbeStatusView};
use crate::credential_probe::ProbeError;
#[cfg(test)]
use crate::hardlinks::Hardlinks;
use crate::operator_routes::OperatorRoutes;

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .merge(cleanup::operator_routes())
        .merge(library_scan::operator_routes())
        .merge(library_settings::operator_routes())
        .merge(download_settings::operator_routes())
        .merge(setup_status::operator_routes())
        .merge(metadata_settings::operator_routes())
        .merge(plex_settings::operator_routes())
        .merge(jellyfin_settings::operator_routes())
        .merge(subtitle_settings::operator_routes())
        .merge(security_status::operator_routes())
        .merge(webhooks_settings::operator_routes())
        .merge(reconcile_settings::operator_routes())
        .merge(indexer_settings::operator_routes())
        .merge(browse_settings::operator_routes())
        .merge(indexers::operator_routes())
        .merge(download_clients::operator_routes())
        .merge(root_folders::operator_routes())
        .merge(quality_profiles::operator_routes())
        .merge(webhooks::operator_routes())
}

/// Render a candidate-credential probe outcome onto the shared `/test` wire
/// result. A passing
/// probe is `healthy`; a failing one is `unhealthy`, or `local_network_refused`,
/// carrying the operator-facing detail (never a secret). Each is `200` — the
/// probe ran; its verdict is in the body.
pub(crate) fn render_probe_result(
    outcome: Result<(), ProbeError>,
) -> (StatusCode, Json<ProbeResult>) {
    let result = match outcome {
        Ok(()) => ProbeResult::passed(),
        Err(err) => ProbeResult::failed(err.message(), err.is_local_network()),
    };
    (StatusCode::OK, Json(result))
}

fn render_probe(outcome: &ProbeOutcome) -> Json<ProbeResult> {
    Json(match outcome {
        ProbeOutcome::Healthy => ProbeResult::passed(),
        ProbeOutcome::Unhealthy(reason) => ProbeResult::failed(reason, false),
        ProbeOutcome::LocalNetworkRefused(reason) => ProbeResult::failed(reason, true),
    })
}

fn render_indexer_probe(probe: &IndexerProbe) -> Json<ProbeResult> {
    match probe {
        IndexerProbe::Verdict(outcome) => render_probe(outcome),
        // A Test runs no Soulseek search, the one search cider's own queue can cut, so this keeps the wire's failed shape.
        IndexerProbe::Cut { reason } => render_probe(&ProbeOutcome::Unhealthy(reason.clone())),
        IndexerProbe::RateLimited { reason, .. } => Json(ProbeResult {
            status: ProbeStatusView::RateLimited,
            detail: Some(reason.clone()),
        }),
    }
}

fn render_client_probe(probe: &ClientProbe) -> Json<ProbeResult> {
    Json(match probe {
        ClientProbe::Answers => ProbeResult::passed(),
        ClientProbe::NoAnswer {
            reason,
            refused_locally,
        } => ProbeResult::failed(reason, *refused_locally),
        ClientProbe::Faulty { reason } => ProbeResult::failed(reason, false),
    })
}

// A request stores a permit, so the wait resolves on its first poll; with none
// stored it stays pending. No clock is involved either way.
#[cfg(test)]
fn hardlink_check_requested(hardlinks: &Hardlinks) -> bool {
    hardlinks.check_requested().now_or_never().is_some()
}

// The wait resolves on its first poll once a restart was asked for.
#[cfg(test)]
pub(crate) fn restart_requested(restart: &crate::restart::RestartTrigger) -> bool {
    restart.requested().now_or_never().is_some()
}

// Every credential probe fails, as a server refusing the credential would.
#[cfg(test)]
pub(crate) struct RefusingProbe;

#[cfg(test)]
pub(crate) const PROBE_REFUSED: &str = "the server refused the credential";

#[cfg(test)]
#[async_trait::async_trait]
impl crate::credential_probe::CredentialProbe for RefusingProbe {
    async fn probe_metadata(
        &self,
        _settings: &cider_storage::MetadataSettingsUpdate,
    ) -> Result<(), ProbeError> {
        Err(ProbeError::new(PROBE_REFUSED))
    }

    async fn probe_plex(
        &self,
        _settings: &cider_storage::PlexSettingsUpdate,
    ) -> Result<(), ProbeError> {
        Err(ProbeError::new(PROBE_REFUSED))
    }

    async fn probe_jellyfin(
        &self,
        _settings: &cider_storage::JellyfinSettingsUpdate,
    ) -> Result<(), ProbeError> {
        Err(ProbeError::new(PROBE_REFUSED))
    }

    async fn plex_sections(
        &self,
        _settings: &cider_storage::PlexSettingsUpdate,
    ) -> Result<Vec<plex_settings::PlexSectionView>, ProbeError> {
        Err(ProbeError::new(PROBE_REFUSED))
    }

    async fn probe_subtitles(
        &self,
        _order: &cider_storage::WorkOrder,
    ) -> Result<Vec<subtitle_settings::SubtitleSample>, ProbeError> {
        Err(ProbeError::new(PROBE_REFUSED))
    }
}
