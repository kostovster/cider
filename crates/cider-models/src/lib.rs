//! The client of an OpenAI-style model server, and what it is asked:
//! [`Translator`] a question in writing, the listening model a stretch of sound.
//! Every failure of either is a [`ModelError`].

use std::error::Error as StdError;
use std::time::Duration;

use async_trait::async_trait;
use cider_http::egress::EgressRefused;
use cider_http::error::HttpError;
use serde_json::Value;
use thiserror::Error;

mod client;

pub use client::{ModelsClient, ModelsConfig};

/// One request to the translating model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub prompt: String,
    /// The JSON schema the answer follows.
    pub schema: Value,
    /// The longest answer to wait for, in the model's tokens.
    pub answer_tokens: u32,
}

/// A model that answers questions in writing.
#[async_trait]
pub trait Translator: Send + Sync {
    /// The model's answer, a text in the form `question.schema` names.
    async fn answer(&self, question: &Question) -> Result<String, ModelError>;
}

/// A stretch of speech as the listening model wrote it down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spoken {
    /// Its start, from the start of the sound.
    pub from: Duration,
    /// Its end, from the start of the sound.
    pub until: Duration,
    pub text: String,
}

/// Why the models gave no answer. No variant's text carries the API key.
#[derive(Debug, Error)]
pub enum ModelError {
    /// The egress guard refused the address; nothing was sent.
    #[error("{source}")]
    EgressRefused {
        #[source]
        source: EgressRefused,
    },
    /// No connection, no answer in time, or a server that cannot answer now
    /// (`408`, `429`, any `5xx`).
    #[error("model server unreachable: {source}")]
    Unreachable {
        #[source]
        source: HttpError,
    },
    /// The API key was refused, or one is asked for (`401`, `403`).
    #[error("model server authentication failed")]
    AuthFailed,
    /// Nothing answers at the requested path (`404`).
    #[error("model server answered not found")]
    NotFound,
    /// The server answered a `3xx`; the redirect was not followed.
    #[error("model server redirected the request")]
    Redirected,
    /// The answer's body is not one of an OpenAI-style server.
    #[error("the server is not a model server: {reason}")]
    NotAModelServer {
        /// What could not be read, and where. Never a quoted response value.
        reason: String,
    },
    /// The server refused this one request (any other `4xx`).
    #[error("model server refused the request: {source}")]
    Refused {
        #[source]
        source: HttpError,
    },
    /// The model stopped before its answer had an end.
    #[error("the model's answer was cut off")]
    CutOff,
    /// The address does not parse, the key cannot go in a request header, or
    /// the client could not be built.
    #[error("model client error: {source}")]
    Build {
        #[source]
        source: Box<dyn StdError + Send + Sync>,
    },
}

impl ModelError {
    /// Whether every other request to this address would fail the same way
    /// now, whatever it asks.
    #[must_use]
    pub const fn is_of_the_address(&self) -> bool {
        match self {
            Self::EgressRefused { .. }
            | Self::Unreachable { .. }
            | Self::AuthFailed
            | Self::NotFound
            | Self::Redirected
            | Self::NotAModelServer { .. }
            | Self::Build { .. } => true,
            Self::Refused { .. } | Self::CutOff => false,
        }
    }
}

#[cfg(test)]
mod test {
    use cider_http::error::HttpError;
    use cider_http::test_util;

    use super::ModelError;

    #[test]
    fn only_a_refused_request_and_a_cut_answer_are_the_request_s_own() {
        for error in [
            ModelError::EgressRefused {
                source: test_util::egress_refused("this address is refused"),
            },
            ModelError::Unreachable {
                source: HttpError::Timeout,
            },
            ModelError::AuthFailed,
            ModelError::NotFound,
            ModelError::Redirected,
            ModelError::NotAModelServer {
                reason: "unexpected JSON at line 1 column 7".to_owned(),
            },
            ModelError::Build {
                source: "no such address".into(),
            },
        ] {
            assert!(error.is_of_the_address(), "{error} stops every request");
        }
        for error in [
            ModelError::Refused {
                source: HttpError::Timeout,
            },
            ModelError::CutOff,
        ] {
            assert!(!error.is_of_the_address(), "{error} is of one request");
        }
    }
}
