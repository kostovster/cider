//! The credential probes the metadata, Plex and Jellyfin settings routes run
//! before they store a row, and the Test of the subtitle settings.

use async_trait::async_trait;
use cider_common::error::CiderError;
use cider_storage::{
    JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate, WorkOrder,
};

use crate::config_routes::plex_settings::PlexSectionView;
use crate::config_routes::subtitle_settings::SubtitleSample;

/// A candidate credential failed its live authentication probe. It never
/// carries the credential value.
#[derive(Debug, Clone)]
pub struct ProbeError {
    message: String,
    local_network: bool,
}

impl ProbeError {
    /// Build an error from an operator-facing message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            local_network: false,
        }
    }

    /// The server is on this machine or the home network, and only the
    /// operator's local-network switch keeps cider from it.
    #[must_use]
    pub fn local_network(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            local_network: true,
        }
    }

    /// Whether only the operator's local-network switch keeps cider from the
    /// server.
    #[must_use]
    pub const fn is_local_network(&self) -> bool {
        self.local_network
    }

    /// The operator-facing message (never contains a secret).
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProbeError {}

impl From<ProbeError> for CiderError {
    fn from(err: ProbeError) -> Self {
        if err.local_network {
            Self::LocalNetworkRefused(err.message)
        } else {
            Self::BadRequest(err.message)
        }
    }
}

/// Probes candidate metadata, Plex, Jellyfin and subtitle settings against the
/// live services, persisting nothing.
///
/// Every method receives the already-merged (omit-keeps-stored), decrypted
/// settings. The MusicBrainz leg has no credential, so a metadata probe with no
/// TMDB key has nothing to authenticate and passes.
#[async_trait]
pub trait CredentialProbe: Send + Sync {
    /// Validate the metadata credentials without persisting.
    ///
    /// # Errors
    /// [`ProbeError`] when a present TMDB key fails to authenticate.
    async fn probe_metadata(&self, settings: &MetadataSettingsUpdate) -> Result<(), ProbeError>;

    /// Validate the Plex credential without persisting.
    ///
    /// # Errors
    /// [`ProbeError`] when a configured Plex URL + token fails to
    /// authenticate.
    async fn probe_plex(&self, settings: &PlexSettingsUpdate) -> Result<(), ProbeError>;

    /// Validate the Jellyfin URL and API key without persisting.
    ///
    /// # Errors
    /// [`ProbeError`] carrying the plain-language Test sentence when a
    /// configured server fails the probe.
    async fn probe_jellyfin(&self, settings: &JellyfinSettingsUpdate) -> Result<(), ProbeError>;

    /// List the Plex server's movie, TV and music library sections with the
    /// supplied credential, without persisting.
    ///
    /// # Errors
    /// [`ProbeError`] when no Plex URL + token is configured, or the server
    /// rejects the token or cannot be reached.
    async fn plex_sections(
        &self,
        settings: &PlexSettingsUpdate,
    ) -> Result<Vec<PlexSectionView>, ProbeError>;

    /// One short sentence in each language of `order`: the English one is
    /// cider's own, the others are the translating model's.
    ///
    /// # Errors
    /// [`ProbeError`] carrying the plain-language Test sentence when the server
    /// lacks a model of `order`, or a request to it fails.
    async fn probe_subtitles(&self, order: &WorkOrder) -> Result<Vec<SubtitleSample>, ProbeError>;
}

/// A prober that probes nothing: every call succeeds.
pub struct NoopProbe;

#[async_trait]
impl CredentialProbe for NoopProbe {
    async fn probe_metadata(&self, _settings: &MetadataSettingsUpdate) -> Result<(), ProbeError> {
        Ok(())
    }

    async fn probe_plex(&self, _settings: &PlexSettingsUpdate) -> Result<(), ProbeError> {
        Ok(())
    }

    async fn probe_jellyfin(&self, _settings: &JellyfinSettingsUpdate) -> Result<(), ProbeError> {
        Ok(())
    }

    async fn plex_sections(
        &self,
        _settings: &PlexSettingsUpdate,
    ) -> Result<Vec<PlexSectionView>, ProbeError> {
        Ok(Vec::new())
    }

    async fn probe_subtitles(&self, _order: &WorkOrder) -> Result<Vec<SubtitleSample>, ProbeError> {
        Ok(Vec::new())
    }
}
