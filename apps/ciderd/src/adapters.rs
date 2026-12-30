//! The clients cider reaches its metadata providers, media servers, webhook
//! subscribers and subtitle models through, each built from its config.

use std::sync::Arc;

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::settings_validation::{
    EgressPolicy, JELLYFIN_URL_LABEL, MODELS_URL_LABEL, PLEX_URL_LABEL,
};
use cider_events::{BusConfig, EventBus};
use cider_http::egress::EgressGuard;
use cider_mediaserver::{JellyfinClient, JellyfinConfig, PlexClient, PlexConfig, PlexSections};
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_metadata::wikimedia::{WikimediaClient, WikimediaConfig};
use cider_metadata::{MusicMetadataProviderCore, SeriesMetadataProviderCore};
use cider_models::{ModelError, ModelsClient, ModelsConfig};
use cider_storage::{Storage, WorkOrder};

use crate::config::{JellyfinBlock, MusicBrainzBlock, PlexBlock, TmdbBlock};

const PLEX_RATE_LIMIT_CAPACITY: std::num::NonZeroU32 = match std::num::NonZeroU32::new(30) {
    Some(cap) => cap,
    None => unreachable!(),
};
// A cleanup asks Plex once per 200 views of its whole watch history and once
// per title enough accounts watched, so a window of a minute would hold a run
// for minutes.
const PLEX_RATE_LIMIT_REFILL_SECS: u64 = 1;

// A refresh costs one listing plus one POST per matching library, so 60 calls
// allow 30 refreshes a minute.
const JELLYFIN_RATE_LIMIT_CAPACITY: std::num::NonZeroU32 = match std::num::NonZeroU32::new(60) {
    Some(cap) => cap,
    None => unreachable!(),
};
const JELLYFIN_RATE_LIMIT_REFILL_SECS: u64 = 60;

// Fails the build when a provider stops implementing the trait the TV or music
// library holds it as.
const _: fn() = || {
    fn assert_series_provider<T: SeriesMetadataProviderCore>() {}
    fn assert_music_provider<T: MusicMetadataProviderCore>() {}
    assert_series_provider::<TmdbProvider>();
    assert_music_provider::<MusicBrainzProvider>();
};

/// Build the EventBus over the enabled stored subscribers.
///
/// `egress` is the live policy cell, not a boot copy of its value, so a later
/// opt-in flip re-filters the list.
///
/// # Errors
/// Returns the storage error when the subscriber rows cannot be read, or
/// `reqwest::Error` when the bus's HTTP delivery client fails to build.
pub async fn build_event_bus(
    storage: &Storage,
    workers: usize,
    egress: &EgressPolicy,
) -> Result<(Arc<EventBus>, tokio::task::JoinHandle<()>), anyhow::Error> {
    let subscribers = cider_api::live_subscribers(storage, egress).await?;
    let config = BusConfig {
        workers,
        egress: egress.clone(),
        ..BusConfig::default()
    };
    let (bus, dispatcher) = EventBus::start(config, subscribers)?;
    Ok((Arc::new(bus), dispatcher))
}

/// Build a TMDB provider from the TMDB config, or `None` when no key is set.
///
/// # Errors
/// Returns an error string when the key is present but the provider fails to
/// build (TLS / HTTP-client init).
pub fn build_tmdb(config: &TmdbBlock) -> Result<Option<TmdbProvider>, String> {
    let Some(api_key) = &config.api_key else {
        return Ok(None);
    };
    let mut tmdb_config = TmdbConfig::new(api_key.expose().to_owned())
        .map_err(|err| format!("invalid TMDB config: {err}"))?
        .with_region(config.region.clone());
    if let Some(base) = &config.base_url {
        let base_url =
            BaseUrl::parse(base).map_err(|err| format!("invalid TMDB base_url: {err}"))?;
        let raw_image = config.image_base_url.as_deref().ok_or_else(|| {
            "[metadata.tmdb].image_base_url is required when base_url is set".to_owned()
        })?;
        let image_url = url::Url::parse(raw_image)
            .map_err(|err| format!("invalid TMDB image_base_url: {err}"))?;
        tmdb_config = tmdb_config.with_base_urls(base_url, image_url);
    }
    TmdbProvider::create(tmdb_config)
        .map(Some)
        .map_err(|err| format!("build TMDB provider: {err}"))
}

/// Build a MusicBrainz provider from the MusicBrainz config, or `None` when no
/// `user_agent` is set.
///
/// MusicBrainz bans the default `cider/<version>` UA, so without a configured
/// descriptive UA the music surface fails closed (unconfigured) rather than
/// reaching MusicBrainz with a banned UA and earning a block.
///
/// # Errors
/// Returns an error string when the `user_agent` is present but the provider
/// fails to build (blank UA, malformed base-URL override, a non-https /
/// non-loopback base-URL scheme, or TLS / HTTP-client init).
pub fn build_musicbrainz(config: &MusicBrainzBlock) -> Result<Option<MusicBrainzProvider>, String> {
    let Some(user_agent) = &config.user_agent else {
        return Ok(None);
    };
    let mut mb_config = MusicBrainzConfig::new(user_agent.clone())
        .map_err(|err| format!("invalid MusicBrainz config: {err}"))?;
    if let Some(base) = &config.base_url {
        let base_url =
            BaseUrl::parse(base).map_err(|err| format!("invalid MusicBrainz base_url: {err}"))?;
        require_secure_base_url(base_url.as_url())?;
        mb_config = mb_config.with_base_url(base_url);
    }
    MusicBrainzProvider::create(mb_config)
        .map(Some)
        .map_err(|err| format!("build MusicBrainz provider: {err}"))
}

/// Build the keyless Wikimedia image/bio enrichment client from the same
/// MusicBrainz config, reusing its descriptive `user_agent` (Wikimedia's
/// UA policy is the same shape as MusicBrainz's). `Ok(None)` when no `user_agent`
/// is set — enrichment then stays unwired and artists simply carry no image/bio.
///
/// # Errors
/// Returns an error string when the `user_agent` is present but the client fails
/// to build (blank UA, or TLS / HTTP-client init).
pub fn build_wikimedia(config: &MusicBrainzBlock) -> Result<Option<WikimediaClient>, String> {
    let Some(user_agent) = &config.user_agent else {
        return Ok(None);
    };
    let wm_config = WikimediaConfig::new(user_agent.clone())
        .map_err(|err| format!("invalid Wikimedia config: {err}"))?;
    WikimediaClient::create(wm_config)
        .map(Some)
        .map_err(|err| format!("build Wikimedia client: {err}"))
}

/// Build a Plex client from the Plex config, or `None` when it is incomplete
/// (no URL or no token — Plex is optional). Every request the client makes is
/// judged by `egress`, a live handle, so an operator's opt-out reaches it
/// without a rebuild.
///
/// # Errors
/// Returns an error string when both URL and token are present but the URL is
/// malformed or the client fails to build.
pub fn build_plex(config: &PlexBlock, egress: EgressPolicy) -> Result<Option<PlexClient>, String> {
    let (Some(raw_url), Some(token)) = (&config.url, &config.token) else {
        return Ok(None);
    };
    let url = BaseUrl::parse(raw_url).map_err(|err| format!("invalid plex url: {err}"))?;
    let sections = PlexSections {
        movies: config.movies_section.clone(),
        series: config.series_section.clone(),
        music: config.music_section.clone(),
    };
    let plex_config = PlexConfig::new(
        url,
        cider_common::config::SecretString::new(token.expose().to_owned()),
        sections,
        cider_http::egress::EgressGuard::for_policy(egress, PLEX_URL_LABEL),
    );
    let limiter = server_limiter(PLEX_RATE_LIMIT_CAPACITY, PLEX_RATE_LIMIT_REFILL_SECS);
    PlexClient::create(plex_config, limiter, cider_http::retry::DEFAULT_POLICY)
        .map(Some)
        .map_err(|err| format!("build plex client: {err}"))
}

/// Build a Jellyfin client from the overlaid settings row, or `None` when it
/// is incomplete (no URL or no API key — Jellyfin is optional). Every request
/// the client makes is judged by `egress`, a live handle, so an operator's
/// opt-out reaches it without a rebuild.
///
/// # Errors
/// Returns an error string when both URL and key are present but the URL is
/// malformed or the client fails to build.
pub fn build_jellyfin(
    config: &JellyfinBlock,
    egress: EgressPolicy,
) -> Result<Option<JellyfinClient>, String> {
    let (Some(raw_url), Some(api_key)) = (&config.url, &config.api_key) else {
        return Ok(None);
    };
    let url = BaseUrl::parse(raw_url).map_err(|err| format!("invalid jellyfin url: {err}"))?;
    let jellyfin_config = JellyfinConfig::new(
        url,
        cider_common::config::SecretString::new(api_key.expose().to_owned()),
        cider_http::egress::EgressGuard::for_policy(egress, JELLYFIN_URL_LABEL),
    );
    let limiter = server_limiter(
        JELLYFIN_RATE_LIMIT_CAPACITY,
        JELLYFIN_RATE_LIMIT_REFILL_SECS,
    );
    JellyfinClient::create(jellyfin_config, limiter, cider_http::retry::DEFAULT_POLICY)
        .map(Some)
        .map_err(|err| format!("build jellyfin client: {err}"))
}

/// Build the client of the models `order` names. Every request it makes is
/// judged by `egress`, a live handle.
///
/// # Errors
/// [`ModelError::Build`] when the address is malformed, the key cannot go in a
/// request header or the client fails to build.
pub fn build_models(order: &WorkOrder, egress: EgressPolicy) -> Result<ModelsClient, ModelError> {
    BaseUrl::parse(&order.url)
        .map_err(|source| ModelError::Build {
            source: Box::new(source),
        })
        .and_then(|url| {
            ModelsClient::create(ModelsConfig {
                url,
                api_key: order.api_key.clone().map(SecretString::new),
                translating_model: order.translating_model.clone(),
                egress: EgressGuard::for_policy(egress, MODELS_URL_LABEL),
            })
        })
}

// The only legitimate `http` use is a local mirror or the test wiremock server on `127.0.0.1` / `localhost`.
fn require_secure_base_url(url: &url::Url) -> Result<(), String> {
    if url.scheme() == "https" {
        return Ok(());
    }
    let is_loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if url.scheme() == "http" && is_loopback {
        return Ok(());
    }
    Err(format!(
        "[metadata.music].base_url must be https (got scheme {:?}); http is allowed only for a \
         loopback mirror",
        url.scheme(),
    ))
}

fn server_limiter(
    capacity: std::num::NonZeroU32,
    refill_secs: u64,
) -> cider_http::rate_limit::PerHostBucket {
    cider_http::rate_limit::PerHostBucket::new(cider_http::rate_limit::BucketConfig {
        capacity,
        refill_period: std::time::Duration::from_secs(refill_secs),
    })
}

#[cfg(test)]
mod test;
