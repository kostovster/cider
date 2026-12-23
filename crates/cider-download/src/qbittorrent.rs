//! qBittorrent Web API (v5.x) adapter behind [`DownloadClient`].
//!
//! Supports both authentication modes the operator may run:
//! - **Subnet-whitelist** (`WebUI\LocalHostAuth=false`) — no credentials,
//!   the Web API trusts the caller's source address.
//! - **Username/password** — login via `POST /api/v2/auth/login`, with the
//!   session cookie kept in a cookie jar and replayed as an explicit `Cookie`
//!   header; re-authenticates transparently on a `403`.
//!
//! qBittorrent is a private local API, not an etiquette-bound public one, so no
//! per-host rate bucket gates it.
//!
//! Neither the info-hash ([`DownloadHandle::external_id`]) nor any
//! `TorrentFile` content is ever logged.

use std::future::{self, Future};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::DownloadClientKind;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use cider_http::retry::{self, RetryPolicy};
use reqwest::cookie::{CookieStore as _, Jar};
use reqwest::header::COOKIE;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use crate::client::{
    CIDER_CATEGORY, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, NetworkSession, QueueItem, QueueState, ReleaseUrl, WantedFiles,
    WrongService,
};
use crate::endpoint::ClientEndpoint;
use crate::finished_output::FinishedOutput;
use crate::path_mapping::PathMappings;

const PATH_API: [&str; 2] = ["api", "v2"];
// The endpoint paths below are under `PATH_API`.
const PATH_LOGIN: [&str; 2] = ["auth", "login"];
const PATH_TORRENTS_INFO: [&str; 2] = ["torrents", "info"];
const PATH_TORRENTS_ADD: [&str; 2] = ["torrents", "add"];
const PATH_TORRENTS_DELETE: [&str; 2] = ["torrents", "delete"];
const PATH_TORRENTS_STOP: [&str; 2] = ["torrents", "stop"];
const PATH_TORRENTS_START: [&str; 2] = ["torrents", "start"];
const PATH_TORRENTS_FILES: [&str; 2] = ["torrents", "files"];
const PATH_TORRENTS_FILE_PRIO: [&str; 2] = ["torrents", "filePrio"];
const PATH_TORRENTS_DELETE_TAGS: [&str; 2] = ["torrents", "deleteTags"];
// qBittorrent file priority meaning "do not download this file".
const FILE_PRIO_SKIP: &str = "0";
// `filePrio` takes `hash` where `start`, `stop` and `delete` take `hashes`; qBittorrent's `requireParams` (`torrentscontroller.cpp`) says which a route takes.
const FIELD_HASH: &str = "hash";
// `id` file-priority form field — a pipe-separated list of file indices.
const FIELD_FILE_IDS: &str = "id";
const FIELD_PRIORITY: &str = "priority";
const PATH_APP_WEBAPI_VERSION: [&str; 2] = ["app", "webapiVersion"];
// Default save-path endpoint — returns the plain directory string qBittorrent writes completed downloads to, in the client's own (container) view.
const PATH_APP_DEFAULT_SAVE_PATH: [&str; 2] = ["app", "defaultSavePath"];

const FIELD_URLS: &str = "urls";
const FIELD_TORRENTS: &str = "torrents";
const FIELD_CATEGORY: &str = "category";
const FIELD_SAVEPATH: &str = "savepath";
// `stopped` multipart field — `"true"` enqueues paused.
const FIELD_STOPPED: &str = "stopped";
const FIELD_TAGS: &str = "tags";
const ADD_TAG_PREFIX: &str = "cider-";
const QUERY_FILTER: &str = "filter";
const QUERY_CATEGORY: &str = "category";
const QUERY_TAG: &str = "tag";
const QUERY_HASH: &str = "hash";
// `filter=all` selects every torrent regardless of state.
const FILTER_ALL: &str = "all";
const FIELD_HASHES: &str = "hashes";
const FIELD_DELETE_FILES: &str = "deleteFiles";
const FIELD_USERNAME: &str = "username";
const FIELD_PASSWORD: &str = "password";
const UPLOAD_FILE_NAME: &str = "release.torrent";
const NZB_REJECTION: &str = "qBittorrent cannot download an NZB";
const MAGNET_LISTS_NO_FILES: &str =
    "only some of its files are wanted, and it came as a magnet, which lists none to choose from";

const MAGNET_XT_KEY: &str = "xt";
const MAGNET_BTIH_PREFIX: &str = "urn:btih:";
// Length, in hex characters, of a BitTorrent v1 info-hash (a 20-byte SHA-1).
const INFOHASH_HEX_LEN: usize = 40;

const NOT_ONE_TORRENT: &str = "the handle is not one qBittorrent info-hash";
const LOGIN_OK_BODY: &str = "Ok.";
// How long qBittorrent bans an address by default, so a login refused by the
// ban is asked again once it is over.
const ASK_AGAIN_AFTER: Duration = Duration::from_hours(1);
// qBittorrent counts refused passwords until a login passes or its ban ends,
// however far apart they came, and bans the address at the fifth by default.
// This leaves two of them to the operator's own tries.
const MOST_REFUSALS: u32 = 3;
// `eta` sentinel meaning "unknown" in the info response.
const ETA_UNKNOWN: i64 = -1;
// The serializer clamps every unknown or effectively-infinite ETA to this ceiling instead of emitting [`ETA_UNKNOWN`] — a `metaDL` torrent that has not found a peer reports it — so a value at or above the ceiling carries no information about completion.
const ETA_MAX: i64 = 8_640_000;

// qBittorrent's `add` is asynchronous — a `.torrent` URL is fetched and parsed before the torrent registers — so the first poll can find nothing.
const ADD_POLL_ATTEMPTS: u32 = 10;
const ADD_POLL_INTERVAL: Duration = Duration::from_millis(400);

// `forcedMetaDL` (a force-resumed magnet still fetching metadata) is the forced sibling of `metaDL` — absent from the WebUI API wiki table but emitted by the serializer since 4.x.
const STATES_DOWNLOADING: &[&str] = &[
    "downloading",
    "metaDL",
    "forcedMetaDL",
    "allocating",
    "stalledDL",
    "checkingDL",
    "forcedDL",
    "checkingResumeData",
];
// A paused/stopped torrent whose download HAS finished (`pausedUP`/`stoppedUP`) is download-complete and lives in [`STATES_COMPLETED`].
const STATES_PAUSED: &[&str] = &["pausedDL", "stoppedDL"];
// Only `queuedDL` — a torrent still queued to *download* — belongs here; `queuedUP` is download-complete (see [`STATES_COMPLETED`]).
const STATES_QUEUED: &[&str] = &["queuedDL"];
// In every case the bytes are complete on disk, so the import loops must see `Completed` rather than waiting for a state change that may never come (stopping *seeding* is not a don't-import signal).
const STATES_COMPLETED: &[&str] = &[
    "uploading",
    "stalledUP",
    "checkingUP",
    "forcedUP",
    "queuedUP",
    "pausedUP",
    "stoppedUP",
];
// Always byte-complete; a transient that must NOT be read as `Errored` (which the reconciler retires + blocklists + deletes) nor as `Completed` (which the import loops would scan mid-move).
const STATES_RELOCATING: &[&str] = &["moving"];
// `torrents/info` exposes no error detail beyond the state token, so echoing the bare `error` token produced a contentless "download client reported an error: error" in the blocklist row.
const STATES_ERRORED: &[(&str, &str)] = &[
    (
        "error",
        "qBittorrent flagged the torrent as errored (the client exposes no further detail)",
    ),
    ("missingFiles", "the torrent's files are missing on disk"),
];

// qBittorrent 5.0's, which renamed the pause and resume routes to stop and
// start.
const MIN_WEB_API: WebApiVersion = WebApiVersion {
    major: 2,
    minor: 11,
};

type Mapping = fn(HttpError) -> DownloadError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct WebApiVersion {
    major: u32,
    minor: u32,
}

impl WebApiVersion {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch_reads = parts
            .next()
            .is_none_or(|patch| patch.parse::<u32>().is_ok());
        (patch_reads && parts.next().is_none()).then_some(Self { major, minor })
    }

    fn supported(text: &str) -> Result<(), DownloadError> {
        match Self::parse(text) {
            Some(found) if MIN_WEB_API <= found => Ok(()),
            Some(found) => Err(DownloadError::Rejected {
                reason: format!(
                    "qBittorrent's Web API {found} is older than {MIN_WEB_API}, the oldest cider drives (qBittorrent 5.0)"
                ),
            }),
            None => Err(DownloadError::Rejected {
                reason: format!(
                    "qBittorrent answered no readable Web API version; cider drives Web API {MIN_WEB_API} (qBittorrent 5.0) or newer"
                ),
            }),
        }
    }
}

impl std::fmt::Display for WebApiVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Authentication strategy for the qBittorrent Web API.
#[derive(Debug, Clone)]
pub enum QbitAuth {
    /// LAN subnet-whitelist mode — the Web API trusts the source address,
    /// so no login round-trip is needed.
    SubnetWhitelist,
    /// Username/password mode — login establishes a session cookie.
    Credentials {
        /// Web UI username.
        username: String,
        /// Web UI password.
        password: SecretString,
    },
}

/// Static configuration for one qBittorrent instance.
#[derive(Debug, Clone)]
pub struct QbitConfig {
    pub base_url: BaseUrl,
    pub auth: QbitAuth,
    /// Remote (container) → local (host) download-path translation applied to
    /// every reported `save_path` / `content_path`. Empty is a pure no-op.
    pub path_mappings: PathMappings,
}

/// qBittorrent Web API client implementing [`DownloadClient`].
pub struct QbitClient {
    id: DownloadClientId,
    name: String,
    config: QbitConfig,
    http: Client,
    session: Arc<Jar>,
    // Held while a login is asked, so calls at one moment share its answer.
    refused_login: Mutex<Option<RefusedLogin>>,
    retry_policy: RetryPolicy,
    add_poll_attempts: u32,
    add_poll_interval: Duration,
}

struct RefusedLogin {
    status: StatusCode,
    at: Instant,
    counted: u32,
}

impl RefusedLogin {
    // A 403 is the ban itself, which qBittorrent does not count.
    fn after(earlier: Option<Self>, status: StatusCode) -> Self {
        let counted = earlier.map_or(0, |refused| refused.counted);
        Self {
            status,
            at: Instant::now(),
            counted: if status == StatusCode::FORBIDDEN {
                counted
            } else {
                counted.strict_add(1)
            },
        }
    }

    fn stands(&self) -> bool {
        MOST_REFUSALS <= self.counted || self.at.elapsed() < ASK_AGAIN_AFTER
    }
}

enum Login {
    Accepted,
    Refused(StatusCode),
}

#[derive(Debug, Deserialize)]
struct TorrentInfo {
    hash: String,
    name: String,
    category: String,
    progress: f32,
    state: String,
    size: u64,
    downloaded: u64,
    dlspeed: u64,
    eta: i64,
    save_path: String,
    content_path: String,
}

// The file's index is its position in the array, the space `filePrio` addresses.
#[derive(Debug, Deserialize)]
struct QbitFile {
    name: String,
}

impl QbitClient {
    /// Build a client from config.
    ///
    /// `pub(crate)` so the guarded [`build`](crate::build) factory is the only
    /// way in from outside the crate.
    ///
    /// # Errors
    /// Returns [`DownloadError::Other`] if the underlying TLS-backed
    /// `reqwest::Client` fails to initialise.
    pub(crate) fn create(
        id: DownloadClientId,
        name: String,
        config: QbitConfig,
        retry_policy: RetryPolicy,
        egress: EgressGuard,
    ) -> Result<Self, DownloadError> {
        let session = Arc::new(Jar::default());
        Builder::new()
            .with_redirect_policy(RedirectPolicy::SameOriginOnly)
            .with_cookie_jar(Arc::clone(&session))
            .with_egress_guard(egress)
            .build()
            .map(|http| Self {
                id,
                name,
                config,
                http,
                session,
                refused_login: Mutex::new(None),
                retry_policy,
                add_poll_attempts: ADD_POLL_ATTEMPTS,
                add_poll_interval: ADD_POLL_INTERVAL,
            })
            .map_err(|err| DownloadError::Other {
                source: Box::new(err),
            })
    }

    #[cfg(test)]
    fn set_add_poll(&mut self, attempts: u32, interval: Duration) {
        self.add_poll_attempts = attempts;
        self.add_poll_interval = interval;
    }

    fn api_endpoint(&self, path: &[&str]) -> Url {
        self.config
            .base_url
            .endpoint(&[&PATH_API[..], path].concat())
    }

    // `request` carrying the session cookie of the last login as an explicit header, where [`send`] records it and so strikes an echo of it from an error body.
    // The jar is read at the Web API's path, never the bare base: a base stored as `/qbit` would miss a cookie a reverse proxy scoped to `/qbit/`.
    fn with_session(&self, request: RequestBuilder) -> RequestBuilder {
        match self
            .session
            .cookies(&self.config.base_url.endpoint(&PATH_API))
        {
            Some(cookie) => request.header(COOKIE, cookie),
            None => request,
        }
    }

    // qBittorrent is a private local API, not an etiquette-bound public one, so no per-host rate bucket gates it: the poll loop is already paced by its own interval.
    async fn run<F, Fut, T>(&self, op: F, failed: Mapping) -> Result<T, DownloadError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, HttpError>>,
    {
        retry::with_backoff(self.retry_policy, op)
            .await
            .map_err(failed)
    }

    async fn login(&self) -> Result<(), DownloadError> {
        let QbitAuth::Credentials { username, password } = &self.config.auth else {
            return Ok(());
        };
        let mut refused = self.refused_login.lock().await;
        if refused.as_ref().is_none_or(|refused| !refused.stands()) {
            *refused = match self.ask_login(username, password).await? {
                Login::Accepted => None,
                Login::Refused(status) => Some(RefusedLogin::after(refused.take(), status)),
            };
        }
        refused
            .as_ref()
            .map_or(Ok(()), |refused| Err(login_rejected(refused.status)))
    }

    async fn ask_login(
        &self,
        username: &str,
        password: &SecretString,
    ) -> Result<Login, DownloadError> {
        let url = self.api_endpoint(&PATH_LOGIN);
        let form = [
            (FIELD_USERNAME, username),
            (FIELD_PASSWORD, password.expose()),
        ];
        let answer = retry::with_backoff(self.retry_policy, || async {
            let resp = self.http.post(url.clone()).form(&form).send().await?;
            let status = resp.status();
            // The login body never reaches an error: a host or proxy that
            // echoes the submitted form would put the password into the
            // probe detail and the stored `last_error`.
            if status.is_success() {
                error::read_body_capped(resp)
                    .await
                    .map(|bytes| (status, String::from_utf8_lossy(&bytes).into_owned()))
            } else {
                Err(HttpError::Upstream {
                    status,
                    body: String::new(),
                    retry_after: None,
                    challenged: false,
                })
            }
        })
        .await;
        // qBittorrent 5.2.4 answers the right password 204 with no body and a
        // wrong one 401; 5.0.0 answers both 200, with `Ok.` or `Fails.`.
        match answer {
            Ok((status, body)) => Ok(match body.trim() {
                "" | LOGIN_OK_BODY => Login::Accepted,
                _ => Login::Refused(status),
            }),
            Err(err) => match err.status() {
                Some(status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
                    Ok(Login::Refused(status))
                }
                _ => Err(map_http_error(err)),
            },
        }
    }

    // Login is lazy: in credentials mode the session cookie is replayed across calls, so a login round-trip fires only when an op actually meets a `403` (no session yet, or the cookie expired).
    async fn with_reauth<F, Fut, T>(&self, build: F) -> Result<T, DownloadError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, DownloadError>>,
    {
        match build().await {
            Err(DownloadError::AuthFailed { .. }) => {
                self.login().await?;
                build().await
            }
            other => other,
        }
    }

    // One Web API call: the request `build` makes, carrying the session, sent
    // under the retry policy and its success answer read by `read`, again after
    // a login when it meets an auth failure.
    async fn call<T, B, R, Fut>(
        &self,
        build: B,
        read: R,
        failed: Mapping,
    ) -> Result<T, DownloadError>
    where
        B: Fn() -> RequestBuilder + Send + Sync,
        R: Fn(Response) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T, HttpError>> + Send,
        T: Send,
    {
        self.with_reauth(|| {
            self.run(
                || async {
                    let response = error::send_ok(self.with_session(build())).await?;
                    read(response).await
                },
                failed,
            )
        })
        .await
    }

    async fn get_json<T>(&self, url: Url, failed: Mapping) -> Result<T, DownloadError>
    where
        T: DeserializeOwned + Send,
    {
        self.call(
            || self.http.get(url.clone()),
            |response| async move {
                error::read_body_capped(response).await.and_then(|bytes| {
                    serde_json::from_slice::<T>(&bytes)
                        .map_err(|err| HttpError::Decode(err.to_string()))
                })
            },
            failed,
        )
        .await
    }

    async fn get_text(&self, path: &[&str]) -> Result<String, DownloadError> {
        let url = self.api_endpoint(path);
        self.call(
            || self.http.get(url.clone()),
            |response| async move {
                error::read_body_capped(response)
                    .await
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            },
            map_own_page_error,
        )
        .await
    }

    // The answer is dropped unread.
    async fn post_form(
        &self,
        path: &[&str],
        form: &[(&'static str, String)],
    ) -> Result<(), DownloadError> {
        let url = self.api_endpoint(path);
        self.call(
            || self.http.post(url.clone()).form(form),
            |_response| future::ready(Ok(())),
            map_http_error,
        )
        .await
    }

    async fn fetch_info(&self, tag: Option<&str>) -> Result<Vec<TorrentInfo>, DownloadError> {
        let mut url = self.api_endpoint(&PATH_TORRENTS_INFO);
        url.query_pairs_mut()
            .append_pair(QUERY_FILTER, FILTER_ALL)
            .append_pair(QUERY_CATEGORY, CIDER_CATEGORY)
            .extend_pairs(tag.map(|tag| (QUERY_TAG, tag)));
        self.get_json(url, map_own_page_error).await
    }

    async fn lists(&self, hash: &str) -> Result<bool, DownloadError> {
        self.fetch_info(None)
            .await
            .map(|torrents| torrents.iter().any(|info| info.hash == hash))
    }

    // Answers the new torrent's info-hash, which qBittorrent 5.0.0's own answer
    // (`Ok.`) lacks.
    async fn add(&self, add: &Add) -> Result<String, DownloadError> {
        let url = self.api_endpoint(&PATH_TORRENTS_ADD);
        self.call(
            || self.http.post(url.clone()).multipart(add.form()),
            |response| async move { error::read_body_capped(response).await.map(drop) },
            map_http_error,
        )
        .await?;
        let hash = self.poll_for_tagged(&add.tag).await?;
        // The tag has done its work; one left behind only shows in the client.
        if let Err(err) = self
            .post_form(&PATH_TORRENTS_DELETE_TAGS, &[(FIELD_TAGS, add.tag.clone())])
            .await
        {
            tracing::warn!(
                client = %self.name,
                tag = %add.tag,
                error = %err,
                "qBittorrent kept the tag cider found its new torrent by",
            );
        }
        Ok(hash)
    }

    // Only the tag tells the torrent from one another push or the operator adds
    // meanwhile, or one an earlier push gave up on.
    async fn poll_for_tagged(&self, tag: &str) -> Result<String, DownloadError> {
        for attempt in 0..self.add_poll_attempts {
            if attempt > 0 {
                tokio::time::sleep(self.add_poll_interval).await;
            }
            if let Some(info) = self.fetch_info(Some(tag)).await?.into_iter().next() {
                return Ok(info.hash);
            }
        }
        Err(DownloadError::Rejected {
            reason: "qBittorrent accepted the add but no new torrent appeared".to_owned(),
        })
    }

    // The returned order is the torrent's file order, which is the index space `torrents/filePrio` addresses by position.
    async fn fetch_files(&self, hash: &str) -> Result<Vec<QbitFile>, DownloadError> {
        let mut url = self.api_endpoint(&PATH_TORRENTS_FILES);
        url.query_pairs_mut().append_pair(QUERY_HASH, hash);
        self.get_json(url, map_http_error).await
    }

    async fn with_files(
        &self,
        handle: DownloadHandle,
        files: &FileSelection,
    ) -> Result<DownloadHandle, DownloadError> {
        let FileSelection::Only(wanted) = files else {
            return Ok(handle);
        };
        match self.keep_only(&handle, wanted).await {
            Ok(()) => Ok(handle),
            Err(source) => Err(DownloadError::SelectionRefused {
                handle,
                source: Box::new(source),
            }),
        }
    }

    async fn keep_only(
        &self,
        handle: &DownloadHandle,
        wanted: &WantedFiles,
    ) -> Result<(), DownloadError> {
        // Every file NOT wanted is set to skip; the wanted files keep their
        // default (normal) priority, so no positive set is needed.
        let files = self.fetch_files(&handle.external_id).await?;
        let unwanted: Vec<String> = files
            .iter()
            .enumerate()
            .filter(|(_, file)| !qbit_file_is_wanted(&file.name, wanted.as_slice()))
            .map(|(index, _)| index.to_string())
            .collect();
        // Fail closed if NOTHING matched `wanted`: deprioritizing every file would
        // start a torrent that downloads nothing and silently stalls, and starting
        // one that lists no file would download it whole. qBittorrent then lists
        // the files differently than the metainfo we matched against
        // (separator/encoding drift), so reject rather than half-configure.
        if unwanted.len() == files.len() {
            return Err(DownloadError::CopyRefused {
                reason: "pack file selection matched none of the torrent's files".to_owned(),
                fault: CopyFault::Release,
            });
        }
        if !unwanted.is_empty() {
            self.post_form(
                &PATH_TORRENTS_FILE_PRIO,
                &[
                    (FIELD_HASH, handle.external_id.clone()),
                    (FIELD_FILE_IDS, unwanted.join("|")),
                    (FIELD_PRIORITY, FILE_PRIO_SKIP.to_owned()),
                ],
            )
            .await?;
        }
        self.resume(handle).await
    }
}

// Matches on the full name or a trailing path-boundary suffix, so it is robust to whether the client prefixes the torrent's root directory (it does for multi-file torrents).
fn qbit_file_is_wanted(name: &str, wanted: &[String]) -> bool {
    wanted
        .iter()
        .any(|w| name == w || name.ends_with(&format!("/{w}")))
}

// An unrecognised state fails visibly as [`QueueState::Errored`] carrying the raw string rather than guessing a wrong state.
fn map_state(raw: &str) -> QueueState {
    if STATES_DOWNLOADING.contains(&raw) {
        QueueState::Downloading
    } else if STATES_PAUSED.contains(&raw) {
        QueueState::Paused
    } else if STATES_QUEUED.contains(&raw) {
        QueueState::Queued
    } else if STATES_COMPLETED.contains(&raw) {
        QueueState::Completed
    } else if STATES_RELOCATING.contains(&raw) {
        QueueState::Relocating
    } else if let Some((_, reason)) = STATES_ERRORED.iter().find(|(state, _)| *state == raw) {
        QueueState::Errored {
            reason: (*reason).to_owned(),
        }
    } else {
        QueueState::Errored {
            reason: format!("unrecognised qBittorrent state `{raw}`"),
        }
    }
}

fn map_eta(eta: i64) -> Option<Duration> {
    if eta == ETA_UNKNOWN || ETA_MAX <= eta {
        None
    } else {
        u64::try_from(eta).ok().map(Duration::from_secs)
    }
}

// Rebasing both reported paths through the client's [`PathMappings`] so everything downstream (the import pipeline keys off `content_path`) sees host paths.
fn to_queue_item(
    info: TorrentInfo,
    client_id: DownloadClientId,
    client_name: &str,
    path_mappings: &PathMappings,
) -> QueueItem {
    QueueItem {
        handle: DownloadHandle {
            client_id,
            external_id: info.hash,
        },
        name: info.name,
        client: client_name.to_owned(),
        category: info.category,
        progress: info.progress,
        state: map_state(&info.state),
        size_bytes: info.size,
        downloaded_bytes: info.downloaded,
        speed_bytes_per_sec: info.dlspeed,
        eta: map_eta(info.eta),
        save_path: path_mappings
            .translate(Path::new(&info.save_path))
            .into_owned(),
        content_path: path_mappings
            .translate(Path::new(&info.content_path))
            .into_owned(),
    }
}

fn login_rejected(status: StatusCode) -> DownloadError {
    DownloadError::AuthFailed {
        reason: format!("qBittorrent rejected the login (HTTP {status})"),
    }
}

// A 401 stays a rejection: `with_reauth` logs in again only on an auth
// failure, which a 403 is.
fn map_http_error(err: HttpError) -> DownloadError {
    match err.status() {
        Some(StatusCode::UNAUTHORIZED) => DownloadError::Rejected {
            reason: err.to_string(),
        },
        _ => DownloadError::of_http(err),
    }
}

// Every qBittorrent has a page that names no torrent, so one it does not know
// belongs to another program.
fn map_own_page_error(err: HttpError) -> DownloadError {
    match err.status() {
        Some(StatusCode::NOT_FOUND) => WrongService.into(),
        _ => map_http_error(err),
    }
}

#[async_trait]
impl DownloadClient for QbitClient {
    fn id(&self) -> DownloadClientId {
        self.id
    }

    fn name(&self) -> &str {
        self.name.as_str()
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::new(
            DownloadClientKind::Qbittorrent,
            self.config.base_url.as_url(),
        )
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        // Classify the release up front: a variant qBittorrent cannot service (an
        // NZB, a peer-folder slsk:// release, or a magnet wanted for some of its
        // files) is refused before any network work.
        let payload = add_payload(&request.release_url, &request.files)?;
        // A torrent downloading only some files is added stopped, so its
        // priorities land before any bytes move.
        let (stopped, release_hash) = match request.files {
            FileSelection::Whole => (false, release_infohash(&request.release_url)),
            FileSelection::Only(_) => (true, None),
        };

        // Already present (a duplicate re-grab): take the listed torrent, which
        // qBittorrent refuses to add again (5.0.0 answers 200 `Fails.`, 5.2.4
        // 409 `Conflict`).
        if let Some(hash) = &release_hash
            && self.lists(hash).await?
        {
            return Ok(DownloadHandle {
                client_id: self.id,
                external_id: hash.clone(),
            });
        }

        let add = Add {
            payload,
            save_path: request
                .save_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            stopped,
            tag: format!("{ADD_TAG_PREFIX}{}", Uuid::new_v4().simple()),
        };
        let hash = match (self.add(&add).await, release_hash) {
            // The magnet's torrent registered between the read above and the
            // add, so qBittorrent refused the add and gave its tag to nothing.
            (Err(DownloadError::Rejected { .. }), Some(own)) if self.lists(&own).await? => own,
            (added, _) => added?,
        };
        self.with_files(
            DownloadHandle {
                client_id: self.id,
                external_id: hash,
            },
            &request.files,
        )
        .await
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        // Scoped to cider's category: the import loops act on whatever this
        // returns, and the operator's real Sonarr or Radarr files its torrents
        // in the same qBittorrent. The server-side `category=` filter is
        // re-checked here, so an over-broad filter cannot re-admit their rows.
        Ok(self
            .fetch_info(None)
            .await?
            .into_iter()
            .filter(|info| info.category == CIDER_CATEGORY)
            .map(|info| to_queue_item(info, self.id, &self.name, &self.config.path_mappings))
            .collect())
    }

    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.post_form(
            &PATH_TORRENTS_STOP,
            &[(FIELD_HASHES, info_hash(handle)?.to_owned())],
        )
        .await
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.post_form(
            &PATH_TORRENTS_START,
            &[(FIELD_HASHES, info_hash(handle)?.to_owned())],
        )
        .await
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        self.post_form(
            &PATH_TORRENTS_DELETE,
            &[
                (FIELD_HASHES, info_hash(handle)?.to_owned()),
                (FIELD_DELETE_FILES, delete_files.to_string()),
            ],
        )
        .await
    }

    // qBittorrent deletes a torrent's own files on a removal with them.
    async fn finished_output(
        &self,
        _handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        Ok(None)
    }

    async fn health(&self) -> Result<(), DownloadError> {
        WebApiVersion::supported(&self.get_text(&PATH_APP_WEBAPI_VERSION).await?)
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        let raw = self.get_text(&PATH_APP_DEFAULT_SAVE_PATH).await?;
        // Rebase the container-view directory onto the host through the same
        // `PathMappings` `to_queue_item` applies to `save_path`/`content_path`,
        // so the caller (the startup hard-link probe) gets a host path.
        Ok(self
            .config
            .path_mappings
            .translate(Path::new(raw.trim()))
            .into_owned())
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

fn info_hash(handle: &DownloadHandle) -> Result<&str, DownloadError> {
    let hash = handle.external_id.as_str();
    if hash.len() == INFOHASH_HEX_LEN && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(hash)
    } else {
        Err(DownloadError::Rejected {
            reason: NOT_ONE_TORRENT.to_owned(),
        })
    }
}

// Used to make a duplicate grab idempotent (take the torrent qBittorrent already lists rather than report its refusal to add it again).
fn release_infohash(release: &ReleaseUrl) -> Option<String> {
    // A `.torrent`'s hash would need its bencoded `info` dict, which is not worth
    // a parser here; without a hash the duplicate recovery does not engage, and
    // a duplicate stays qBittorrent's refusal.
    let ReleaseUrl::Magnet(magnet) = release else {
        return None;
    };
    let parsed = Url::parse(magnet).ok()?;
    parsed.query_pairs().find_map(|(key, value)| {
        (key == MAGNET_XT_KEY)
            .then(|| value.strip_prefix(MAGNET_BTIH_PREFIX))
            .flatten()
            .and_then(normalise_v1_infohash)
    })
}

fn normalise_v1_infohash(raw: &str) -> Option<String> {
    if raw.len() == INFOHASH_HEX_LEN && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(raw.to_ascii_lowercase())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
enum AddPayload {
    Url(String),
    File(bytes::Bytes),
}

fn add_payload(release: &ReleaseUrl, files: &FileSelection) -> Result<AddPayload, DownloadError> {
    match (release, files) {
        (ReleaseUrl::Magnet(magnet), FileSelection::Whole) => Ok(AddPayload::Url(magnet.clone())),
        (ReleaseUrl::Magnet(_), FileSelection::Only(_)) => Err(DownloadError::CopyRefused {
            reason: MAGNET_LISTS_NO_FILES.to_owned(),
            fault: CopyFault::Release,
        }),
        (ReleaseUrl::TorrentFile { url, content }, _) => Ok(content
            .clone()
            .map_or_else(|| AddPayload::Url(url.to_string()), AddPayload::File)),
        (ReleaseUrl::NzbFile { .. }, _) => Err(DownloadError::Rejected {
            reason: NZB_REJECTION.to_owned(),
        }),
        (ReleaseUrl::PeerFolder { .. }, _) => Err(DownloadError::Rejected {
            reason: "qBittorrent cannot service a peer-folder (slsk://) release".to_owned(),
        }),
    }
}

struct Add {
    payload: AddPayload,
    save_path: Option<String>,
    stopped: bool,
    tag: String,
}

impl Add {
    fn form(&self) -> Form {
        let mut form = Form::new()
            .text(FIELD_CATEGORY, CIDER_CATEGORY)
            .text(FIELD_STOPPED, self.stopped.to_string())
            .text(FIELD_TAGS, self.tag.clone());
        if let Some(path) = &self.save_path {
            form = form.text(FIELD_SAVEPATH, path.clone());
        }
        match &self.payload {
            AddPayload::Url(url) => form.text(FIELD_URLS, url.clone()),
            AddPayload::File(bytes) => {
                let part = Part::bytes(bytes.to_vec()).file_name(UPLOAD_FILE_NAME);
                form.part(FIELD_TORRENTS, part)
            }
        }
    }
}

#[cfg(test)]
mod test;
