//! The credential probes the metadata, Plex and Jellyfin settings routes run,
//! and the Test of the subtitle settings.

use std::time::Duration;

use async_trait::async_trait;
use cider_api::config_routes::plex_settings::{PlexSectionKind, PlexSectionView};
use cider_api::{CredentialProbe, ProbeError, SubtitleSample};
use cider_core::{MediaType, SubtitleLanguage};
use cider_http::egress::EgressRefused;
use cider_http::error::HttpError;
use cider_import::subtitles::translate::{self, TranslateError};
use cider_mediaserver::{JellyfinError, PlexError, PlexSection};
use cider_metadata::{MetadataError, MovieMetadataProviderCore};
use cider_models::ModelError;
use cider_search::AdapterCache;
use cider_storage::{
    JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate, WorkOrder,
};

use crate::adapters;
use crate::config::{CiderdConfig, JellyfinBlock, MetadataConfig, PlexBlock};
use crate::model_turn::ModelTurn;

const PLEX_PROBE_DEADLINE: Duration = Duration::from_secs(20);

const PLEX_AUTH_FAILED: &str = "could not authenticate to Plex with the supplied credentials";
const PLEX_PROBE_NOT_FOUND: &str = "nothing at this URL answers as a Plex server (404 on its \
     token check); use the server's own address, such as http://host:32400, without a /web path";
const PLEX_LISTING_NOT_FOUND: &str = "the server has no Plex library listing at this URL";
const PLEX_REDIRECTED: &str = "This address redirects. Use the server's own address, such as \
     http://host:32400, or use https:// if the server redirects there.";
const PLEX_UNREACHABLE: &str = "Could not reach a Plex server at this address. \
     Check the address and that Plex is running.";
const PLEX_REJECTED: &str = "Plex refused the request. Check the address and the token.";
const PLEX_LISTING_UNREADABLE: &str = "Plex answered, but cider could not read its library list.";

// Longer than a loaded model takes for a few short sentences, and under the API's request timeout.
const SUBTITLES_PROBE_DEADLINE: Duration = Duration::from_secs(25);

const MODELS_UNUSABLE: &str = "cider cannot use this address or API key. Enter both again.";
const MODELS_UNREACHABLE: &str = "Could not reach a model server at this address. \
     Check the address and that the server runs.";
const MODELS_BUSY: &str = "The server could not run the model just now. If other programs use \
     its graphics card, test again when it is free.";
const MODELS_TIMED_OUT: &str = "The models did not answer in time. If they are still starting, \
     test again.";
const MODELS_KEY_REFUSED: &str = "The server did not accept this API key.";
const MODELS_KEY_WANTED: &str = "The server asks for an API key.";
const MODELS_REDIRECTED: &str = "This address redirects. Use the server's own address, or \
     https:// if the server redirects there.";
const NO_MODEL_SERVER: &str = "Nothing at this address answers like an OpenAI-style server. \
     The address usually ends in /v1.";
const NO_TRANSLATION: &str = "The model answered, but not with a translation. \
     Check the translating model's name.";

/// Probes candidate provider, Plex, Jellyfin and subtitle settings against the
/// live services, without storing anything.
pub struct Prober {
    config: CiderdConfig,
    adapter_cache: AdapterCache,
    models: ModelTurn,
    #[cfg(test)]
    jellyfin_probe_deadline: Option<Duration>,
    plex_probe_deadline: Duration,
}

impl Prober {
    /// A prober dialling through `adapter_cache`'s egress policy, whose Test of
    /// the subtitles goes before the work on them at `models`.
    #[must_use]
    pub fn new(config: CiderdConfig, adapter_cache: AdapterCache, models: ModelTurn) -> Self {
        Self {
            config,
            adapter_cache,
            models,
            #[cfg(test)]
            jellyfin_probe_deadline: None,
            plex_probe_deadline: PLEX_PROBE_DEADLINE,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub const fn with_jellyfin_probe_deadline(mut self, deadline: Duration) -> Self {
        self.jellyfin_probe_deadline = Some(deadline);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub const fn with_plex_probe_deadline(mut self, deadline: Duration) -> Self {
        self.plex_probe_deadline = deadline;
        self
    }

    async fn validate_metadata(&self, cfg: &MetadataConfig) -> Result<(), ProbeError> {
        // `build_*` gate on key presence (they return `None` when unconfigured),
        // so an absent key is simply "nothing to probe" — no separate guard.
        if let Some(tmdb) = adapters::build_tmdb(&cfg.tmdb).map_err(ProbeError::new)? {
            map_metadata_probe("TMDB", tmdb.search_movie("cider", None).await)?;
        }
        adapters::build_musicbrainz(&cfg.music).map_err(ProbeError::new)?;
        Ok(())
    }

    // Plex answers a refused token on `GET /:/prefs`; the check gives up as
    // unreachable at the probe deadline.
    async fn validate_plex(&self, block: &PlexBlock) -> Result<(), ProbeError> {
        let Some(client) =
            adapters::build_plex(block, self.adapter_cache.policy()).map_err(ProbeError::new)?
        else {
            return Ok(());
        };
        self.within_deadline(client.check_auth())
            .await
            .map_err(map_plex_probe)
    }

    // A Plex call still unanswered at the probe deadline is an unreachable server.
    async fn within_deadline<T, F>(&self, call: F) -> Result<T, PlexError>
    where
        F: Future<Output = Result<T, PlexError>>,
    {
        tokio::time::timeout(self.plex_probe_deadline, call)
            .await
            .unwrap_or(Err(PlexError::Unreachable {
                source: HttpError::Timeout,
            }))
    }

    async fn validate_jellyfin(&self, block: &JellyfinBlock) -> Result<(), ProbeError> {
        let Some(client) = adapters::build_jellyfin(block, self.adapter_cache.policy())
            .map_err(ProbeError::new)?
        else {
            return Ok(());
        };
        #[cfg(test)]
        let client = match self.jellyfin_probe_deadline {
            Some(deadline) => client.with_probe_deadline(deadline),
            None => client,
        };
        client.check().await.map_err(map_jellyfin_probe)
    }

    async fn sample_subtitles(&self, order: &WorkOrder) -> Result<Vec<SubtitleSample>, ProbeError> {
        let unlisted = |failure: ModelError| models_failure(&failure.into(), order, None);
        let client =
            adapters::build_models(order, self.adapter_cache.policy()).map_err(unlisted)?;
        let offered = client.models().await.map_err(unlisted)?;
        // Its sentences show that the translating model is there; English alone asks it for none.
        let is_unasked = order
            .languages
            .iter()
            .all(|language| matches!(language, SubtitleLanguage::English));
        if let Some(missing) = order
            .listening_model
            .iter()
            .chain(is_unasked.then_some(&order.translating_model))
            .find(|name| !offered.contains(name))
        {
            return Err(ProbeError::new(format!(
                "The server has no model called \"{missing}\"."
            )));
        }
        self.models
            .for_a_test(translate::sample(&client, &order.languages))
            .await
            .map(|sentences| {
                sentences
                    .into_iter()
                    .map(|(language, text)| SubtitleSample {
                        language: language.into(),
                        text,
                    })
                    .collect()
            })
            .map_err(|failure| models_failure(&failure, order, Some(&order.translating_model)))
    }
}

async fn within<F>(deadline: Duration, work: F) -> Result<F::Output, ModelError>
where
    F: Future,
{
    tokio::time::timeout(deadline, work)
        .await
        .map_err(|_elapsed| ModelError::Unreachable {
            source: HttpError::Timeout,
        })
}

/// Why the models of `order` failed, as the sentence the operator reads: never
/// a status, a response body or an error chain. An egress refusal reads as the
/// guard's own text.
///
/// `asked` names the model that was asked; `None` when the server was asked for
/// its list of models, or not at all.
pub fn models_failure(
    failure: &TranslateError,
    order: &WorkOrder,
    asked: Option<&str>,
) -> ProbeError {
    match failure {
        TranslateError::Model(failure) => model_error(failure, order, asked),
        TranslateError::Form { .. } | TranslateError::Story(_) => ProbeError::new(NO_TRANSLATION),
    }
}

fn model_error(failure: &ModelError, order: &WorkOrder, asked: Option<&str>) -> ProbeError {
    match failure {
        ModelError::EgressRefused { source } => egress_failure(source),
        ModelError::Build { .. } => ProbeError::new(MODELS_UNUSABLE),
        ModelError::Unreachable { source } => ProbeError::new(match source {
            HttpError::Timeout => MODELS_TIMED_OUT,
            HttpError::Upstream { .. } => MODELS_BUSY,
            HttpError::Connect(_)
            | HttpError::Decode(_)
            | HttpError::BodyTooLarge { .. }
            | HttpError::EgressRefused(_) => MODELS_UNREACHABLE,
        }),
        ModelError::AuthFailed if order.api_key.is_some() => ProbeError::new(MODELS_KEY_REFUSED),
        ModelError::AuthFailed => ProbeError::new(MODELS_KEY_WANTED),
        ModelError::NotFound | ModelError::Refused { .. } => asked.map_or_else(
            || ProbeError::new(NO_MODEL_SERVER),
            |model| {
                ProbeError::new(format!(
                    "The server refused the model \"{model}\". Check its name."
                ))
            },
        ),
        ModelError::NotAModelServer { .. } => ProbeError::new(NO_MODEL_SERVER),
        ModelError::Redirected => ProbeError::new(MODELS_REDIRECTED),
        ModelError::CutOff => ProbeError::new(NO_TRANSLATION),
    }
}

// Map a metadata provider probe result onto a [`ProbeError`]. A `401`
// (`AuthFailed`) is the canonical bad-credential message; any other failure is
// reported as unreachable so a broken credential is never persisted on a probe
// that could not confirm it.
fn map_metadata_probe<T>(
    provider: &str,
    result: Result<T, MetadataError>,
) -> Result<(), ProbeError> {
    match result {
        Ok(_) => Ok(()),
        Err(MetadataError::AuthFailed { .. }) => Err(ProbeError::new(format!(
            "could not authenticate to {provider} with the supplied credentials"
        ))),
        Err(err) => Err(ProbeError::new(format!(
            "could not reach {provider} to validate the supplied credentials: {err}"
        ))),
    }
}

// Render a failed Plex auth check as the plain sentence the operator reads:
// never a status, a response body or an error chain. An egress refusal reads
// as the guard's own text.
//
// Plex answers a missing or wrong token on `/:/prefs` with `401`, so a `404`
// there means nothing at the URL serves the Plex API — typically the web
// app's `/web` path or another site — not a token or library-section fault.
fn map_plex_probe(err: PlexError) -> ProbeError {
    plex_failure(err, PLEX_PROBE_NOT_FOUND)
}

fn plex_failure(err: PlexError, not_found: &str) -> ProbeError {
    match err {
        PlexError::EgressRefused { source } => egress_failure(&source),
        PlexError::AuthFailed { .. } => ProbeError::new(PLEX_AUTH_FAILED),
        PlexError::NotFound { .. } => ProbeError::new(not_found),
        PlexError::Redirected => ProbeError::new(PLEX_REDIRECTED),
        PlexError::Unreachable { .. } => ProbeError::new(PLEX_UNREACHABLE),
        PlexError::Rejected { .. } => ProbeError::new(PLEX_REJECTED),
        PlexError::Other { .. } => {
            unreachable!("invariant: only building a Plex client fails as Other")
        }
    }
}

// None of these clients follows a redirect, so the refused address is always
// the server's own.
fn egress_failure(refused: &EgressRefused) -> ProbeError {
    if refused.is_local() {
        ProbeError::local_network(refused.reason())
    } else {
        ProbeError::new(refused.reason())
    }
}

// Render a failed Jellyfin Test probe as the plain sentence the operator
// reads: never a status, a response body or an error chain.
// An egress refusal reads as the guard's own text.
fn map_jellyfin_probe(err: JellyfinError) -> ProbeError {
    match err {
        JellyfinError::EgressRefused { source } => egress_failure(&source),
        JellyfinError::Unreachable { .. } => ProbeError::new(
            "Could not reach a Jellyfin server at this address. \
             Check the address and that Jellyfin is running.",
        ),
        JellyfinError::Redirected => ProbeError::new(
            "This address redirects. Use the server's own address, \
             including its base path if Jellyfin has one (for example \
             http://host:8096/jellyfin), or use https:// if the server redirects there.",
        ),
        JellyfinError::NotFound { .. } => ProbeError::new(
            "Nothing at this address answers as a Jellyfin \
             server. Check the address and the base path, without a /web path.",
        ),
        JellyfinError::NotJellyfin => ProbeError::new(
            "The server at this address is not a Jellyfin server. \
             Use the server's own address, without a /web path.",
        ),
        JellyfinError::AuthFailed { .. } => ProbeError::new(
            "Jellyfin did not accept this API key. Create one \
             in Jellyfin under Dashboard, API Keys, and paste it here.",
        ),
        JellyfinError::Decode { .. } => {
            ProbeError::new("Jellyfin answered, but cider could not read its library list.")
        }
        JellyfinError::Rejected { .. } => {
            ProbeError::new("Jellyfin refused the request. Check the address and the API key.")
        }
        JellyfinError::Other { .. } => {
            ProbeError::new("cider could not build a request to Jellyfin from this API key.")
        }
    }
}

// Map a Plex library-listing failure onto a [`ProbeError`]: the sentences
// [`map_plex_probe`] reports, except a `404` and an unreadable listing, which
// are worded for the listing.
fn map_plex_listing(err: PlexError) -> ProbeError {
    match err {
        PlexError::Unreachable {
            source: HttpError::Decode(_) | HttpError::BodyTooLarge { .. },
        } => ProbeError::new(PLEX_LISTING_UNREADABLE),
        other => plex_failure(other, PLEX_LISTING_NOT_FOUND),
    }
}

fn to_section_view(section: PlexSection) -> PlexSectionView {
    PlexSectionView {
        key: section.key,
        title: section.title,
        kind: match section.kind {
            MediaType::Movies => PlexSectionKind::Movies,
            MediaType::Tv => PlexSectionKind::Series,
            MediaType::Music => PlexSectionKind::Music,
        },
    }
}

#[async_trait]
impl CredentialProbe for Prober {
    async fn probe_metadata(&self, settings: &MetadataSettingsUpdate) -> Result<(), ProbeError> {
        let mut cfg = self.config.metadata.clone();
        cfg.apply_settings(settings.clone());
        self.validate_metadata(&cfg).await
    }

    async fn probe_jellyfin(&self, settings: &JellyfinSettingsUpdate) -> Result<(), ProbeError> {
        self.validate_jellyfin(&JellyfinBlock::from(settings.clone()))
            .await
    }

    async fn probe_plex(&self, settings: &PlexSettingsUpdate) -> Result<(), ProbeError> {
        self.validate_plex(&PlexBlock::from(settings.clone())).await
    }

    async fn plex_sections(
        &self,
        settings: &PlexSettingsUpdate,
    ) -> Result<Vec<PlexSectionView>, ProbeError> {
        let Some(client) = adapters::build_plex(
            &PlexBlock::from(settings.clone()),
            self.adapter_cache.policy(),
        )
        .map_err(ProbeError::new)?
        else {
            return Err(ProbeError::new(
                "set the Plex server URL and token to list its libraries",
            ));
        };
        let sections = self
            .within_deadline(client.sections())
            .await
            .map_err(map_plex_listing)?;
        Ok(sections.into_iter().map(to_section_view).collect())
    }

    async fn probe_subtitles(&self, order: &WorkOrder) -> Result<Vec<SubtitleSample>, ProbeError> {
        within(SUBTITLES_PROBE_DEADLINE, self.sample_subtitles(order))
            .await
            .unwrap_or_else(|silence| Err(models_failure(&silence.into(), order, None)))
    }
}

#[cfg(test)]
mod test;
