//! Authenticated config routes: `/api/indexers` + `/api/download-clients`.
//!
//! Each resource exposes list / create / update / delete plus a live
//! `/test` health probe. Secrets live only on the write
//! path: response views ([`view::IndexerView`] / [`view::DownloadClientView`])
//! expose presence flags, never secret values.

pub mod browse_settings;
pub mod cleanup;
pub mod download_clients;
pub mod download_settings;
pub mod indexer_settings;
pub mod indexers;
pub mod jellyfin_settings;
pub mod library_scan;
pub mod metadata_settings;
pub mod plex_settings;
pub mod quality_profiles;
pub mod reconcile_settings;
pub mod root_folders;
pub mod security_status;
pub mod settings;
pub mod setup_status;
pub mod time;
pub mod view;
pub mod webhooks;
pub mod webhooks_settings;

use axum::Json;
use axum::http::StatusCode;
use cider_core::Health;
use cider_search::{ClientProbe, IndexerProbe, ProbeOutcome};
use cider_storage::DownloadClientHealth;
#[cfg(test)]
use futures_util::FutureExt as _;

use crate::config_routes::view::{ProbeResult, ProbeStatusView};
use crate::credential_probe::ProbeError;
#[cfg(test)]
use crate::ws::EventHub;

/// Render a candidate-credential probe outcome onto the shared `/test` wire
/// result. A passing
/// probe is `healthy`; a failing one is `unhealthy` carrying the operator-facing
/// detail (never a secret). Both are `200` — the probe ran; its verdict is in
/// the body.
pub(crate) fn render_probe_result(
    outcome: Result<(), ProbeError>,
) -> (StatusCode, Json<ProbeResult>) {
    let result = match outcome {
        Ok(()) => ProbeResult {
            status: Health::Healthy.into(),
            detail: None,
        },
        Err(err) => ProbeResult {
            status: Health::Unhealthy.into(),
            detail: Some(err.message().to_owned()),
        },
    };
    (StatusCode::OK, Json(result))
}

fn render_probe(outcome: &ProbeOutcome) -> Json<ProbeResult> {
    Json(ProbeResult {
        status: outcome.health().into(),
        detail: outcome.health_detail(),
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
    Json(ProbeResult {
        status: probe.health().into(),
        detail: probe.reason().map(str::to_owned),
    })
}

fn download_client_probe_health(probe: &ClientProbe, checked_at: i64) -> DownloadClientHealth {
    DownloadClientHealth {
        checked_at,
        health: probe.health(),
        last_error: probe.reason().map(str::to_owned),
    }
}

// A request stores a permit, so the wait resolves on its first poll; with none
// stored it stays pending. No clock is involved either way.
#[cfg(test)]
fn hardlink_check_requested(hub: &EventHub) -> bool {
    hub.hardlink_probe_requested().now_or_never().is_some()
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
}
