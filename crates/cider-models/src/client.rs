//! The requests to one OpenAI-style address.

use std::error::Error as StdError;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{AnswerForm, ModelError, Question, Spoken, Translator};

// The first answer may wait for the server to load its model, behind another program's work.
const ANSWER_LIMIT: Duration = Duration::from_mins(15);
// A server without a graphics card can take many times as long as the sound it is sent lasts.
const HEARING_LIMIT: Duration = Duration::from_mins(30);

const AUTH_SCHEME: &str = "Bearer";

const SEGMENTS_MODELS: [&str; 1] = ["models"];
const SEGMENTS_ANSWER: [&str; 2] = ["chat", "completions"];
const SEGMENTS_HEARING: [&str; 2] = ["audio", "transcriptions"];

const ROLE_USER: &str = "user";
const ANSWER_FORMAT: &str = "json_schema";
const ANSWER_NAME: &str = "answer";
// The end of an answer the model finished by itself.
const FINISHED: &str = "stop";
const NO_ANSWER: &str = "no text in choices[0].message.content";
const NO_CONNECTION: &str = "no connection in time";

const SOUND_FILE_NAME: &str = "sound.mp3";
const SOUND_TYPE: &str = "audio/mpeg";
const HEARING_FORMAT: &str = "verbose_json";
const HEARING_TIMES: &str = "segment";
const HEARING_LANGUAGE: &str = "en";
const SEGMENT_TIME: &str = "the start or end of a segment";

/// Where the models answer and which of them translates.
#[derive(Debug, Clone)]
pub struct ModelsConfig {
    /// The address with its path, such as `http://192.168.1.10:8086/v1`. Every
    /// request goes under this path.
    pub url: BaseUrl,
    /// `None` sends no key. Redacted in `Debug`.
    pub api_key: Option<SecretString>,
    pub translating_model: String,
    /// The egress guard every request is judged by ([`cider_http::egress`]).
    pub egress: EgressGuard,
}

/// The client of one OpenAI-style address. Each request goes out once.
pub struct ModelsClient {
    url: BaseUrl,
    authorization: Option<HeaderValue>,
    translating_model: String,
    egress: EgressGuard,
    http: Client,
}

impl ModelsClient {
    /// # Errors
    /// [`ModelError::Build`] when the key cannot go in a request header or the
    /// HTTP client cannot be initialised.
    pub fn create(config: ModelsConfig) -> Result<Self, ModelError> {
        let authorization = config.api_key.as_ref().map(bearer).transpose()?;
        Builder::new()
            .with_redirect_policy(RedirectPolicy::None)
            .with_egress_guard(config.egress.clone())
            .with_timeout(HEARING_LIMIT)
            .build()
            .map(|http| Self {
                url: config.url,
                authorization,
                translating_model: config.translating_model,
                egress: config.egress,
                http,
            })
            .map_err(build_failure)
    }

    /// The names of the models the server offers.
    pub async fn models(&self) -> Result<Vec<String>, ModelError> {
        let request = self.http.get(self.url.endpoint(&SEGMENTS_MODELS));
        self.ask::<Listing>(request)
            .await
            .map(|listing| listing.data.into_iter().map(|model| model.id).collect())
    }

    /// The English speech in `mp3`, in the order the listening model gives it;
    /// a stretch without text is left out.
    pub async fn hear(&self, listening_model: &str, mp3: Bytes) -> Result<Vec<Spoken>, ModelError> {
        let form = hearing_form(listening_model, mp3)?;
        let request = self
            .http
            .post(self.url.endpoint(&SEGMENTS_HEARING))
            .multipart(form);
        self.ask::<Transcript>(request)
            .await?
            .segments
            .into_iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .map(Spoken::try_from)
            .collect()
    }

    async fn ask<T>(&self, request: RequestBuilder) -> Result<T, ModelError>
    where
        T: DeserializeOwned,
    {
        // The client dials an IP literal without resolving it, so the guard's
        // resolver never sees it.
        if let Some(source) = self.egress.literal_refusal(self.url.as_url()) {
            return Err(ModelError::EgressRefused { source });
        }
        let request = match &self.authorization {
            Some(key) => request.header(AUTHORIZATION, key.clone()),
            None => request,
        };
        read(request)
            .await
            .map_err(of_http)
            .and_then(|body| decode(&body))
    }

    fn completion_request<'question>(
        &'question self,
        question: &'question Question,
    ) -> CompletionRequest<'question> {
        CompletionRequest {
            model: &self.translating_model,
            messages: [UserMessage {
                role: ROLE_USER,
                content: &question.prompt,
            }],
            max_tokens: question.answer_tokens,
            response_format: ResponseFormat {
                kind: ANSWER_FORMAT,
                json_schema: NamedSchema {
                    name: ANSWER_NAME,
                    strict: true,
                    schema: &question.form,
                },
            },
        }
    }
}

#[async_trait]
impl Translator for ModelsClient {
    async fn answer(&self, question: &Question) -> Result<String, ModelError> {
        let request = self
            .http
            .post(self.url.endpoint(&SEGMENTS_ANSWER))
            .timeout(ANSWER_LIMIT)
            .json(&self.completion_request(question));
        self.ask::<Completion>(request)
            .await
            .and_then(Completion::text)
    }
}

#[derive(Serialize)]
struct CompletionRequest<'question> {
    model: &'question str,
    messages: [UserMessage<'question>; 1],
    max_tokens: u32,
    response_format: ResponseFormat<'question>,
}

#[derive(Serialize)]
struct UserMessage<'question> {
    role: &'static str,
    content: &'question str,
}

#[derive(Serialize)]
struct ResponseFormat<'question> {
    #[serde(rename = "type")]
    kind: &'static str,
    json_schema: NamedSchema<'question>,
}

#[derive(Serialize)]
struct NamedSchema<'question> {
    name: &'static str,
    strict: bool,
    schema: &'question AnswerForm,
}

#[derive(Deserialize)]
struct Listing {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

impl Completion {
    fn text(self) -> Result<String, ModelError> {
        match self.choices.into_iter().next() {
            Some(choice) if choice.finish_reason != FINISHED => Err(ModelError::CutOff),
            Some(Choice {
                message: Message {
                    content: Some(text),
                },
                ..
            }) => Ok(text),
            Some(_) | None => Err(not_a_model_server(NO_ANSWER)),
        }
    }
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: String,
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: Option<String>,
}

#[derive(Deserialize)]
struct Transcript {
    segments: Vec<Segment>,
}

// Its times are seconds from the start of the sound.
#[derive(Deserialize)]
struct Segment {
    start: f64,
    end: f64,
    text: String,
}

impl TryFrom<Segment> for Spoken {
    type Error = ModelError;

    fn try_from(segment: Segment) -> Result<Self, Self::Error> {
        let time = |seconds| {
            Duration::try_from_secs_f64(seconds)
                .map_err(|no_time| not_a_model_server(&format!("{SEGMENT_TIME}: {no_time}")))
        };
        Ok(Self {
            from: time(segment.start)?,
            until: time(segment.end)?,
            text: segment.text.trim().to_owned(),
        })
    }
}

fn bearer(key: &SecretString) -> Result<HeaderValue, ModelError> {
    HeaderValue::from_str(&format!("{AUTH_SCHEME} {}", key.expose()))
        .map(|mut value| {
            value.set_sensitive(true);
            value
        })
        .map_err(build_failure)
}

fn hearing_form(listening_model: &str, mp3: Bytes) -> Result<Form, ModelError> {
    Part::stream(mp3)
        .file_name(SOUND_FILE_NAME)
        .mime_str(SOUND_TYPE)
        .map(|sound| {
            Form::new()
                .part("file", sound)
                .text("model", listening_model.to_owned())
                .text("response_format", HEARING_FORMAT)
                .text("timestamp_granularities[]", HEARING_TIMES)
                .text("language", HEARING_LANGUAGE)
        })
        .map_err(build_failure)
}

async fn read(request: RequestBuilder) -> Result<Vec<u8>, HttpError> {
    let response = error::send(request).await.map_err(unanswered)?;
    if response.status().is_success() {
        error::read_body_capped(response).await
    } else {
        Err(error::map_response(response).await)
    }
}

// `HttpError` calls both a timeout: a machine that takes no connection and a model that thinks for too long.
fn unanswered(failure: reqwest::Error) -> HttpError {
    let is_unconnected = failure.is_connect();
    match HttpError::from(failure) {
        HttpError::Timeout if is_unconnected => HttpError::Connect(NO_CONNECTION.to_owned()),
        other => other,
    }
}

fn decode<T>(body: &[u8]) -> Result<T, ModelError>
where
    T: DeserializeOwned,
{
    // serde's own message quotes response values, so only the position is kept.
    serde_json::from_slice(body).map_err(|unexpected| ModelError::NotAModelServer {
        reason: format!(
            "unexpected JSON at line {} column {}",
            unexpected.line(),
            unexpected.column()
        ),
    })
}

fn build_failure<E>(source: E) -> ModelError
where
    E: StdError + Send + Sync + 'static,
{
    ModelError::Build {
        source: Box::new(source),
    }
}

fn not_a_model_server(reason: &str) -> ModelError {
    ModelError::NotAModelServer {
        reason: reason.to_owned(),
    }
}

fn of_http(source: HttpError) -> ModelError {
    match source {
        HttpError::EgressRefused(source) => ModelError::EgressRefused { source },
        HttpError::Decode(_) | HttpError::BodyTooLarge { .. } => {
            not_a_model_server(&source.to_string())
        }
        HttpError::Timeout | HttpError::Connect(_) => ModelError::Unreachable { source },
        HttpError::Upstream { status, .. } => match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ModelError::AuthFailed,
            StatusCode::NOT_FOUND => ModelError::NotFound,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => {
                ModelError::Unreachable { source }
            }
            _ if status.is_redirection() => ModelError::Redirected,
            _ if status.is_client_error() => ModelError::Refused { source },
            _ => ModelError::Unreachable { source },
        },
    }
}

#[cfg(test)]
mod test;
