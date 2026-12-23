mod parse;
mod sign_in;

use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_core::IndexerCategory;
use cider_http::client::RedirectPolicy;
use cider_http::error::{self, HttpError};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::DEFAULT_POLICY;
use cider_http::throttled::Runner;
use regex::Regex;
use reqwest::{Client, Response};
use tokio::sync::RwLock;
use url::Url;

use crate::error::IndexerError;
use crate::indexer::{Grabbable, Indexer, IndexerId, SearchAnswer};
use crate::request::SearchRequest;
use crate::session::Session;
use crate::trackers::grab::is_login_wall;
use crate::trackers::{self, Page, TrackerConfig};

use self::parse::TitleNormalizer;
use self::sign_in::SignIn;

const PATH_SEARCH: &str = "forum/tracker.php";
const PARAM_NM: &str = "nm";
const HEALTH_QUERY: &str = "linux";
// Operator-facing message when the provisioned cookie has expired (captcha-gated cookie path; no automatic re-login).
const REPROVISION_MESSAGE: &str =
    "RuTracker session expired — re-provision the bb_session cookie in indexer settings";
const RELOGIN_FAILED_MESSAGE: &str =
    "RuTracker still logged out after re-login — check the indexer username and password";
const KEYWORD_WILDCARD_PATTERN: &str = r"[^a-zA-Zа-яА-ЯёЁ0-9]+";
const KEYWORD_WILDCARD: &str = "%";

// Two requests per three-second window, tighter than the other adapters'
// buckets: RuTracker bans aggressive scraping.
const RATE_LIMIT: BucketConfig = BucketConfig {
    capacity: match NonZeroU32::new(2) {
        Some(cap) => cap,
        None => unreachable!(),
    },
    refill_period: Duration::from_secs(3),
};

/// A configured RuTracker indexer instance.
pub struct RutrackerIndexer {
    config: TrackerConfig,
    client: Client,
    grab_client: Client,
    login_client: Client,
    runner: Runner,
    sign_in: SignIn,
    session: RwLock<Option<Session>>,
    normalizer: TitleNormalizer,
    keyword_wildcard: Regex,
}

impl RutrackerIndexer {
    /// # Errors
    /// Returns [`IndexerError::Other`] if an HTTP client or a
    /// title-normalisation pattern fails to initialise.
    pub fn create(config: TrackerConfig) -> Result<Self, IndexerError> {
        Self::assemble(config, PerHostBucket::new(RATE_LIMIT))
    }

    fn assemble(config: TrackerConfig, rate_limiter: PerHostBucket) -> Result<Self, IndexerError> {
        // Both clients apply the session cookie as an explicit header, which
        // reqwest replays across redirects; `SameOriginOnly` stops a malicious
        // tracker from 302-ing to a foreign host to capture the cookie.
        let client = trackers::client(
            RedirectPolicy::SameOriginOnly,
            config.timeout,
            config.egress.clone(),
        )?;
        let grab_client = trackers::client(
            RedirectPolicy::SameOriginOnly,
            config.timeout,
            config.egress.clone(),
        )?;
        // The login client must NOT follow redirects: RuTracker's login POST
        // 302s with the session cookie ON the redirect response and an empty
        // body. Following the 302 to index.php would read index.php's cookies
        // (no session) and lose the auth cookie, so login is given its own
        // no-redirect client while search/grab keep the same-origin clients.
        let login_client =
            trackers::client(RedirectPolicy::None, config.timeout, config.egress.clone())?;
        let sign_in = SignIn::new(&config.auth);
        let normalizer = TitleNormalizer::create().map_err(|err| IndexerError::Other {
            source: Box::new(err),
        })?;
        let keyword_wildcard =
            Regex::new(KEYWORD_WILDCARD_PATTERN).map_err(|err| IndexerError::Other {
                source: Box::new(err),
            })?;
        let session = RwLock::new(config.session.clone());
        Ok(Self {
            config,
            client,
            grab_client,
            login_client,
            runner: Runner::new(rate_limiter, DEFAULT_POLICY),
            sign_in,
            session,
            normalizer,
            keyword_wildcard,
        })
    }

    fn search_url(&self, query: &str) -> Result<Url, IndexerError> {
        let mut url = trackers::endpoint(&self.config.base_url, PATH_SEARCH)?;
        let term = self
            .keyword_wildcard
            .replace_all(query, KEYWORD_WILDCARD)
            .into_owned();
        url.query_pairs_mut().append_pair(PARAM_NM, &term);
        Ok(url)
    }

    async fn ensure_session(&self) -> Result<Session, IndexerError> {
        if let Some(session) = self.session.read().await.as_ref() {
            return Ok(session.clone());
        }
        let resolved = self
            .sign_in
            .session(
                &self.login_client,
                &self.runner,
                trackers::rate_limit_key(&self.config.base_url, &self.config.name),
                &self.config.base_url,
            )
            .await?;
        *self.session.write().await = Some(resolved.clone());
        Ok(resolved)
    }

    async fn clear_session(&self) {
        *self.session.write().await = None;
    }

    // A walled answer under a password clears the cached session, signs in
    // again and fetches exactly once more; a still-walled retry is terminal,
    // so a rejected credential never loops. A cookie or no credential asks the
    // operator to re-provision instead.
    async fn with_session<T, F, Fut>(
        &self,
        fetch: F,
        walled: fn(&T) -> bool,
    ) -> Result<T, IndexerError>
    where
        F: Fn(Session) -> Fut + Sync,
        Fut: Future<Output = Result<T, IndexerError>> + Send,
        T: Send,
    {
        let answer = fetch(self.ensure_session().await?).await?;
        match (walled(&answer), self.sign_in.relogs_in()) {
            (false, _) => Ok(answer),
            (true, false) => Err(IndexerError::AuthFailed {
                reason: REPROVISION_MESSAGE.to_owned(),
            }),
            (true, true) => {
                self.clear_session().await;
                let retried = fetch(self.ensure_session().await?).await?;
                if walled(&retried) {
                    Err(IndexerError::AuthFailed {
                        reason: RELOGIN_FAILED_MESSAGE.to_owned(),
                    })
                } else {
                    Ok(retried)
                }
            }
        }
    }

    async fn run_get<T, R, Fut>(
        &self,
        client: &Client,
        url: &Url,
        session: &Session,
        read: R,
    ) -> Result<T, IndexerError>
    where
        R: Fn(Response) -> Fut + Sync,
        Fut: Future<Output = Result<T, HttpError>> + Send,
        T: Send,
    {
        self.runner
            .run(
                trackers::rate_limit_key(&self.config.base_url, &self.config.name),
                || async {
                    let response = error::send_ok(session.apply(client.get(url.clone()))).await?;
                    read(response).await
                },
            )
            .await
            .map_err(IndexerError::from)
    }

    async fn authed_get(&self, url: &Url) -> Result<Page, IndexerError> {
        self.with_session(
            |session| async move {
                self.run_get(&self.client, url, &session, |response| {
                    Page::read(response, decode_cp1251)
                })
                .await
            },
            |page: &Page| parse::is_logged_out(&page.body),
        )
        .await
    }

    // The `.torrent` is binary, so it is returned verbatim, never decoded.
    async fn grab_bytes(&self, url: &Url) -> Result<Bytes, IndexerError> {
        // The session cookie goes only to the tracker's own origin: a link
        // another indexer served, or a reply forged, is refused unfetched.
        if url.origin() != self.config.base_url.origin() {
            return Err(IndexerError::ForeignGrabLink);
        }
        self.with_session(
            |session| async move {
                self.run_get(&self.grab_client, url, &session, |response| async move {
                    error::read_body_capped(response).await.map(Bytes::from)
                })
                .await
            },
            |bytes: &Bytes| is_login_wall(bytes, parse::is_logged_out),
        )
        .await
    }
}

fn decode_cp1251(bytes: &[u8]) -> String {
    encoding_rs::WINDOWS_1251.decode(bytes).0.into_owned()
}

#[async_trait]
impl Indexer for RutrackerIndexer {
    fn id(&self) -> IndexerId {
        self.config.id
    }

    fn name(&self) -> &str {
        self.config.name.as_str()
    }

    fn supported_categories(&self) -> &BTreeSet<IndexerCategory> {
        &self.config.categories
    }

    fn request_timeout(&self) -> Option<Duration> {
        self.config.timeout
    }

    async fn search(&self, request: SearchRequest) -> Result<SearchAnswer, IndexerError> {
        let url = self.search_url(&request.query)?;
        let page = self.authed_get(&url).await?;
        parse::releases(&page.body, &self.config.base_url, &self.normalizer)
            .map(|releases| page.answer(releases))
            .map_err(IndexerError::from)
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let url = self.search_url(HEALTH_QUERY)?;
        let page = self.authed_get(&url).await?;
        match parse::releases(&page.body, &self.config.base_url, &self.normalizer) {
            Ok(releases) if releases.is_empty() => Err(IndexerError::Other {
                source: "rutracker returned no rows for the health query".into(),
            }),
            Ok(_) => Ok(()),
            Err(failure) => Err(IndexerError::Other {
                source: failure.detail.into(),
            }),
        }
    }
}

#[async_trait]
impl Grabbable for RutrackerIndexer {
    async fn grab(&self, download_url: &Url) -> Result<Bytes, IndexerError> {
        self.grab_bytes(download_url).await
    }

    async fn current_session(&self) -> Option<Session> {
        self.session.read().await.clone()
    }
}

#[cfg(test)]
mod test;
