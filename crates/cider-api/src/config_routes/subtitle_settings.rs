//! The subtitles' admin surface: `/api/subtitle-settings`, whether cider makes
//! subtitles, in which languages and with which models, and `/api/subtitles`,
//! how far it is with them.
//!
//! The API key is a secret: the GET view exposes only a presence flag, and the
//! PUT follows the omit-keeps-stored merge. A request whose URL the egress
//! policy refuses, or whose merged key no header can carry, is a `400`.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::routing::{get, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_common::settings_validation;
use cider_storage::{MissingPart, Storage, SubtitleChoices, SubtitleSettings};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::settings::{self, SecretUpdate};
use crate::config_routes::view::{ProbeResult, ProbeStatusView};
use crate::credential_probe::{CredentialProbe, ProbeError};
use crate::operator_routes::OperatorRoutes;
use crate::state::WebhookPolicy;
use crate::subtitles_live::{SubtitleLanguageView, SubtitlesLive, SubtitlesView};

const ROUTE_SUBTITLE_SETTINGS: &str = "/api/subtitle-settings";
const ROUTE_SUBTITLE_SETTINGS_TEST: &str = "/api/subtitle-settings/test";
const ROUTE_SUBTITLES: &str = "/api/subtitles";

const ADDRESS_MISSING: &str = "Enter the address of the models.";
const TRANSLATING_MODEL_MISSING: &str = "Enter the translating model.";
const LANGUAGE_MISSING: &str = "Tick at least one language.";
const MODELS_CREDENTIAL: &str = "models' API key";

/// The subtitle settings as the UI reads them. The API key is reduced to a
/// presence flag; it never appears in a response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SubtitleSettingsView {
    /// Whether cider writes the missing subtitles beside its movies and
    /// episodes.
    pub make_subtitles: bool,
    /// The languages chosen, each once.
    pub languages: Vec<SubtitleLanguageView>,
    /// Base URL of the models, with its path, or `None` when unconfigured.
    #[schema(required = true)]
    pub url: Option<String>,
    /// Whether an API key is stored.
    pub has_api_key: bool,
    /// Name of the model that translates, or `None` when unconfigured.
    #[schema(required = true)]
    pub translating_model: Option<String>,
    /// Name of the model that writes down speech; with `None` a title whose
    /// English is in its sound alone gets no subtitles.
    #[schema(required = true)]
    pub listening_model: Option<String>,
    /// Last write time, Unix seconds, or `None` when never edited.
    #[schema(required = true)]
    pub updated_at: Option<i64>,
}

impl From<SubtitleSettings> for SubtitleSettingsView {
    fn from(settings: SubtitleSettings) -> Self {
        let choices = settings.choices;
        Self {
            make_subtitles: choices.make_subtitles,
            languages: choices.languages.into_iter().map(Into::into).collect(),
            url: choices.url,
            has_api_key: choices.api_key.is_some(),
            translating_model: choices.translating_model,
            listening_model: choices.listening_model,
            updated_at: settings.updated_at,
        }
    }
}

/// The `PUT /api/subtitle-settings` and `POST /api/subtitle-settings/test`
/// body, the whole row.
///
/// Every field but `api_key` is required, and a stray key is a 400. A blank
/// text counts as `null`. The API key is a tri-state secret: omitted or blank
/// keeps the stored key, `null` clears it, a value sets it.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSubtitleSettingsRequest {
    /// Whether cider makes subtitles; `true` needs a URL, a translating model
    /// and a language.
    pub make_subtitles: bool,
    /// The languages to make.
    pub languages: BTreeSet<SubtitleLanguageView>,
    /// Base URL of an OpenAI-style server, which usually ends in `/v1`, or
    /// `null` for unconfigured. Validated when present.
    // Named, so that serde takes an absent field for a mistake and not for `null`.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub url: Option<String>,
    /// New API key, `null` to clear, or omitted to keep the stored one.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub api_key: SecretUpdate,
    /// Name of the model that translates, or `null`.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub translating_model: Option<String>,
    /// Name of the model that writes down speech, or `null` to skip the titles
    /// whose English is in their sound alone.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub listening_model: Option<String>,
}

/// One short sentence: the English one is cider's own, any other the
/// translating model's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SubtitleSample {
    pub language: SubtitleLanguageView,
    pub text: String,
}

/// Result of a Test of the subtitle settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SubtitleTestResult {
    pub status: ProbeStatusView,
    /// Human-readable detail on a non-healthy Test, or `null`.
    #[schema(required = true)]
    pub detail: Option<String>,
    /// The sentence in each language asked for; empty on a non-healthy Test.
    pub sentences: Vec<SubtitleSample>,
}

impl From<Result<Vec<SubtitleSample>, ProbeError>> for SubtitleTestResult {
    fn from(outcome: Result<Vec<SubtitleSample>, ProbeError>) -> Self {
        let (ProbeResult { status, detail }, sentences) = match outcome {
            Ok(sentences) => (ProbeResult::passed(), sentences),
            Err(err) => (
                ProbeResult::failed(err.message(), err.is_local_network()),
                Vec::new(),
            ),
        };
        Self {
            status,
            detail,
            sentences,
        }
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_SUBTITLE_SETTINGS,
            get(get_subtitle_settings).put(update_subtitle_settings),
        )
        .route(ROUTE_SUBTITLE_SETTINGS_TEST, post(test_subtitle_settings))
        .route(ROUTE_SUBTITLES, get(get_subtitles))
}

/// Read the subtitle settings. The API key is exposed as a presence flag only.
#[utoipa::path(
    get, path = "/api/subtitle-settings", tag = "subtitles",
    responses((status = 200, description = "The current subtitle settings", body = SubtitleSettingsView))
)]
pub async fn get_subtitle_settings(
    State(storage): State<Storage>,
) -> Result<Json<SubtitleSettingsView>, CiderError> {
    let settings = storage.subtitle_settings().get().await?;
    Ok(Json(settings.into()))
}

/// Overwrite the subtitle settings, which apply at once. The API key follows
/// the omit-keeps-stored merge.
///
/// The models are not asked: a save succeeds while they are away. Switched off,
/// a half-filled row is stored as it is, and so is an address in a home network
/// cider may not reach yet: it is refused once the switch goes on.
#[utoipa::path(
    put, path = "/api/subtitle-settings", tag = "subtitles",
    request_body = UpdateSubtitleSettingsRequest,
    responses(
        (status = 200, description = "The stored settings", body = SubtitleSettingsView),
        (status = 400, description = "A field failed validation, or the switch is on and a part it needs is missing"),
    )
)]
pub async fn update_subtitle_settings(
    State(storage): State<Storage>,
    State(live): State<SubtitlesLive>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdateSubtitleSettingsRequest>,
) -> Result<Json<SubtitleSettingsView>, CiderError> {
    let request = body.into_inner();
    // Nothing dials the address while the switch is off. Refused all the same, one the home
    // network's own switch forbids since it was saved would keep this one on.
    let allow_private = policy.allow_private() || !request.make_subtitles;
    let choices = checked_update(&storage, allow_private, request).await?;
    if choices.make_subtitles {
        choices
            .work_order()
            .map_err(|part| CiderError::BadRequest(asked_for(part).to_owned()))?;
    }
    let stored = storage
        .subtitle_settings()
        .put(&choices, Timestamp::now().as_second())
        .await?;
    live.settings_saved();
    Ok(Json(stored.into()))
}

/// Have the models translate one short sentence into each language of the
/// supplied settings WITHOUT persisting them, whatever the switch says.
/// The English one is the sentence itself.
///
/// The API key follows the same omit-keeps-stored merge as the PUT. The verdict
/// is a `200` body, not an HTTP error. With no address, translating model or
/// language the verdict is `unhealthy` and names the first that is missing.
#[utoipa::path(
    post, path = "/api/subtitle-settings/test", tag = "subtitles",
    request_body = UpdateSubtitleSettingsRequest,
    responses(
        (status = 200, description = "The verdict, with the sentences of a healthy one", body = SubtitleTestResult),
        (status = 400, description = "The request body, URL or API key was malformed"),
    )
)]
pub async fn test_subtitle_settings(
    State(storage): State<Storage>,
    State(probe): State<Arc<dyn CredentialProbe>>,
    State(policy): State<WebhookPolicy>,
    body: AppJson<UpdateSubtitleSettingsRequest>,
) -> Result<Json<SubtitleTestResult>, CiderError> {
    let choices = checked_update(&storage, policy.allow_private(), body.into_inner()).await?;
    let outcome = match choices.work_order() {
        Ok(order) => probe.probe_subtitles(&order).await,
        Err(part) => Err(ProbeError::new(asked_for(part))),
    };
    Ok(Json(outcome.into()))
}

/// Read how far the library's videos have subtitles and what is in the making.
///
/// It also has cider look at the videos it has not seen yet, so the counts come
/// up while the switch is still off.
#[utoipa::path(
    get, path = "/api/subtitles", tag = "subtitles",
    responses((status = 200, description = "The counts per language and the work", body = SubtitlesView))
)]
pub async fn get_subtitles(
    State(storage): State<Storage>,
    State(live): State<SubtitlesLive>,
) -> Result<Json<SubtitlesView>, CiderError> {
    live.wake();
    SubtitlesView::read(&storage, &live).await.map(Json)
}

async fn checked_update(
    storage: &Storage,
    allow_private: bool,
    request: UpdateSubtitleSettingsRequest,
) -> Result<SubtitleChoices, CiderError> {
    let url = filled(request.url);
    if let Some(url) = url.as_deref() {
        settings_validation::validate_egress_url(
            url,
            allow_private,
            settings_validation::MODELS_URL_LABEL,
        )?;
        settings_validation::refuse_url_credentials(
            url,
            settings_validation::MODELS_URL_LABEL,
            settings_validation::MODELS_URL_CREDENTIALS_FIX,
        )?;
    }
    let current = storage.subtitle_settings().get().await?.choices;
    settings::guard_stored_secret_against_url_change(
        settings::CredentialRequest {
            url: url.as_deref(),
            rides_stored: request.api_key.rides_stored(),
        },
        settings::StoredCredential {
            url: current.url.as_deref(),
            present: current.api_key.is_some(),
        },
        MODELS_CREDENTIAL,
    )?;
    let api_key = settings::merge_secret(request.api_key, current.api_key);
    if let Some(key) = api_key.as_deref() {
        settings_validation::validate_models_api_key(key)?;
    }
    Ok(SubtitleChoices {
        make_subtitles: request.make_subtitles,
        languages: request.languages.into_iter().map(Into::into).collect(),
        url,
        api_key,
        translating_model: filled(request.translating_model),
        listening_model: filled(request.listening_model),
    })
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

const fn asked_for(part: MissingPart) -> &'static str {
    match part {
        MissingPart::Address => ADDRESS_MISSING,
        MissingPart::TranslatingModel => TRANSLATING_MODEL_MISSING,
        MissingPart::Language => LANGUAGE_MISSING,
    }
}

#[cfg(test)]
mod test;
