//! The request path the metadata adapters share: a throttled, retried GET of
//! a JSON body, and one mapping of a failed request onto [`MetadataError`]
//! through the provider's own status table.

use std::error::Error;

use cider_common::base_url::BaseUrl;
use cider_http::client::Builder;
use cider_http::error::{self, HttpError};
use cider_http::rate_limit::PerHostBucket;
use cider_http::retry::RetryPolicy;
use cider_http::throttled::Runner;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::MetadataError;

/// The [`MetadataError`] a provider's HTTP status stands for.
#[derive(Debug, Clone, Copy)]
pub enum Status {
    AuthFailed,
    NotFound,
    RateLimited,
}

/// A provider's status table; a status it does not name is
/// [`MetadataError::Unreachable`].
pub type StatusTable = &'static [(u16, Status)];

pub struct Requester {
    http: Client,
    runner: Runner,
    statuses: StatusTable,
}

impl Requester {
    /// The requester over the client `builder` builds; a client that does not
    /// build is [`MetadataError::Other`].
    pub fn build(
        builder: Builder,
        limiter: PerHostBucket,
        retry: RetryPolicy,
        statuses: StatusTable,
    ) -> Result<Self, MetadataError> {
        builder
            .build()
            .map(|http| Self {
                http,
                runner: Runner::new(limiter, retry),
                statuses,
            })
            .map_err(into_other)
    }

    /// GET `url` under the runner, a rate-limit token per attempt, and read its
    /// JSON body as a `T`. A body that is no JSON is
    /// [`MetadataError::Unreachable`]; one of another shape is
    /// [`MetadataError::Malformed`] naming `context`.
    pub async fn get<T>(&self, url: &Url, context: &str) -> Result<T, MetadataError>
    where
        T: DeserializeOwned,
    {
        self.runner
            .run(url.host_str().unwrap_or_default(), || {
                attempt(&self.http, url)
            })
            .await
            .map_err(|err| self.to_metadata_error(err))
            .and_then(|value| {
                serde_json::from_value(value).map_err(|err| MetadataError::Malformed {
                    detail: format!("{context}: {err}"),
                })
            })
    }

    fn to_metadata_error(&self, err: HttpError) -> MetadataError {
        let status = err.status().map(|status| status.as_u16());
        let meaning = self
            .statuses
            .iter()
            .find_map(|(code, meaning)| (Some(*code) == status).then_some(*meaning));
        match meaning {
            Some(Status::AuthFailed) => MetadataError::AuthFailed {
                reason: err.to_string(),
            },
            Some(Status::NotFound) => MetadataError::NotFound,
            Some(Status::RateLimited) => MetadataError::RateLimited,
            None => MetadataError::Unreachable { source: err },
        }
    }
}

/// `base` joined with `segments`, its query the `fixed` pair, then `params` in
/// order.
pub fn endpoint(
    base: &BaseUrl,
    segments: &[&str],
    fixed: (&str, &str),
    params: &[(&str, &str)],
) -> Url {
    let mut url = base.endpoint(segments);
    url.query_pairs_mut()
        .append_pair(fixed.0, fixed.1)
        .extend_pairs(params);
    url
}

async fn attempt(http: &Client, url: &Url) -> Result<Value, HttpError> {
    let resp = error::send_ok(http.get(url.clone())).await?;
    let bytes = error::read_body_capped(resp).await?;
    serde_json::from_slice(&bytes).map_err(|err| HttpError::Decode(err.to_string()))
}

pub fn into_other<E>(err: E) -> MetadataError
where
    E: Error + Send + Sync + 'static,
{
    MetadataError::Other {
        source: Box::new(err),
    }
}
