//! Boot-sourcing of the DB-backed settings rows into the effective config.
//!
//! Reads the settings rows once at boot and copies them into the effective
//! config, after storage opens and migrations run and before any collaborator
//! or `ApiState` wiring. The rows are the only source: a row never written holds
//! its seeded defaults.

use anyhow::Context as _;

use cider_common::settings_validation::{self, validate_plex_url};
use cider_storage::{JellyfinSettings, MetadataSettings, PlexSettings, Storage, WebhooksSettings};

use crate::config::{CiderdConfig, JellyfinBlock, MetadataConfig, PlexBlock, WebhooksConfig};

/// A settings row held a value the effective config cannot represent — a torn
/// post-migration state, surfaced loudly rather than silently coerced.
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    /// The webhooks `workers` count did not fit `usize` (negative or too large).
    #[error("webhooks `workers` value {0} is out of range")]
    Workers(i64),
    /// The stored Plex URL failed the write-boundary egress / shape validation —
    /// a corrupted or hostile row (e.g. a link-local / cloud-metadata host),
    /// surfaced loudly rather than serving an SSRF target.
    #[error("plex url in the settings row is invalid: {0}")]
    PlexUrl(String),
    /// The stored Jellyfin URL failed the write-boundary egress / shape
    /// validation.
    #[error("jellyfin url in the settings row is invalid: {0}")]
    JellyfinUrl(String),
    /// The stored Jellyfin API key has a shape Jellyfin's `Authorization`
    /// header cannot carry. Carries the refusal sentence, never the key.
    #[error("jellyfin api key in the settings row is invalid: {0}")]
    JellyfinApiKey(String),
}

/// Read every DB-backed settings row and overlay it onto `cfg`.
///
/// Runs after migrations and before any collaborator / `ApiState` wiring so the
/// builders consume the effective (row-overlaid) config.
pub async fn apply(cfg: &mut CiderdConfig, storage: &Storage) -> anyhow::Result<()> {
    let metadata = storage
        .metadata_settings()
        .get()
        .await
        .context("read metadata settings row")?;
    overlay_metadata(&mut cfg.metadata, &metadata);

    // Read the webhooks row before the plex overlay: the Plex-URL egress gate
    // keys off its `allow_private`.
    let webhooks = storage
        .webhooks_settings()
        .get()
        .await
        .context("read webhooks settings row")?;
    let allow_private = webhooks.allow_private;

    let plex = storage
        .plex_settings()
        .get()
        .await
        .context("read plex settings row")?;
    overlay_plex(&mut cfg.plex, &plex, allow_private).context("overlay plex settings")?;

    let jellyfin = storage
        .jellyfin_settings()
        .get()
        .await
        .context("read jellyfin settings row")?;
    overlay_jellyfin(&mut cfg.jellyfin, &jellyfin, allow_private)
        .context("overlay jellyfin settings")?;

    overlay_webhooks(&mut cfg.webhooks, &webhooks).context("overlay webhooks settings")?;

    Ok(())
}

/// Overlay the metadata provider credentials, region, and MusicBrainz UA from
/// the row. The `base_url` escape hatches are not stored and stay whatever the
/// TOML gave.
pub fn overlay_metadata(cfg: &mut MetadataConfig, row: &MetadataSettings) {
    cfg.apply_settings(row.to_update());
}

/// Overlay the Plex URL, token, and section ids from the row.
///
/// The stored URL is held to the write-boundary SSRF guard under the effective
/// `allow_private` before it is overlaid: a URL that fails (a link-local /
/// cloud-metadata host, or a loopback / private host without the opt-in) is a
/// corrupted or hostile row, so boot fails loudly.
///
/// # Errors
/// [`OverlayError::PlexUrl`] when the stored URL fails egress / shape validation.
pub fn overlay_plex(
    cfg: &mut PlexBlock,
    row: &PlexSettings,
    allow_private: bool,
) -> Result<(), OverlayError> {
    if let Some(url) = row.url.as_deref() {
        validate_plex_url(url, allow_private)
            .map_err(|err| OverlayError::PlexUrl(err.to_string()))?;
    }
    *cfg = PlexBlock::from(row.to_update());
    Ok(())
}

/// Overlay the Jellyfin URL and API key from the row.
///
/// The row overlays only a URL that passes the write-boundary egress check
/// under `allow_private` and a key that passes the write-boundary shape check.
///
/// # Errors
/// [`OverlayError::JellyfinUrl`] when the stored URL fails egress / shape
/// validation; [`OverlayError::JellyfinApiKey`] when the stored key could not
/// be sent in Jellyfin's `Authorization` header.
pub fn overlay_jellyfin(
    cfg: &mut JellyfinBlock,
    row: &JellyfinSettings,
    allow_private: bool,
) -> Result<(), OverlayError> {
    if let Some(url) = row.url.as_deref() {
        settings_validation::validate_jellyfin_url(url, allow_private)
            .map_err(|err| OverlayError::JellyfinUrl(err.to_string()))?;
    }
    if let Some(key) = row.api_key.as_deref() {
        settings_validation::validate_jellyfin_api_key(key)
            .map_err(|err| OverlayError::JellyfinApiKey(err.to_string()))?;
    }
    *cfg = JellyfinBlock::from(row.to_update());
    Ok(())
}

/// Overlay the webhooks inputs the boot path consumes — `workers` (restart-only)
/// and `allow_private` (the boot seed for the live egress cell) — from the row.
///
/// # Errors
/// [`OverlayError::Workers`] when the stored worker count does not fit `usize`.
pub fn overlay_webhooks(
    cfg: &mut WebhooksConfig,
    row: &WebhooksSettings,
) -> Result<(), OverlayError> {
    cfg.workers =
        usize::try_from(row.workers).map_err(|_convert| OverlayError::Workers(row.workers))?;
    cfg.allow_private = row.allow_private;
    Ok(())
}

#[cfg(test)]
mod tests;
