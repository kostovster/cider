//! The NZBGet download-client adapter, over NZBGet's JSON-RPC API
//! (`<url>/jsonrpc`).
//!
//! Every call logs in with the client's username and password and follows no
//! redirect; no error, log line or `Debug` of the client carries either
//! credential.
//!
//! Its handle is `<NZBID>:<digest>`, the digest being the
//! first 16 lowercase hex digits of the SHA-256 of the file name NZBGet reports
//! for the job, so an id NZBGet hands to a later job never names it; a call
//! given any other handle is refused before NZBGet is asked.

use std::cmp::Reverse;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use base64ct::{Base64, Encoding as _};
use cider_common::base_url::BaseUrl;
use cider_common::config::{SECRET_DISPLAY, SecretString};
use cider_common::hex;
use cider_common::redact;
use cider_core::DownloadClientKind;
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use reqwest::{Client, StatusCode};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::client::{
    self, CIDER_CATEGORY, CopyFault, DownloadClient, DownloadClientId, DownloadError,
    DownloadHandle, EnqueueRequest, NetworkSession, QueueItem, QueueState, WrongService,
};
use crate::endpoint::ClientEndpoint;
use crate::finished_output::{FinishedOutput, UnmappedNotice};
use crate::http_client;
use crate::nzb::{self, NzbUpload};
use crate::path_mapping::PathMappings;

const RPC_SEGMENT: &str = "jsonrpc";
const METHOD_APPEND: &str = "append";
const METHOD_LIST_GROUPS: &str = "listgroups";
const METHOD_HISTORY: &str = "history";
const METHOD_STATUS: &str = "status";
const METHOD_CONFIG: &str = "config";
const METHOD_EDIT_QUEUE: &str = "editqueue";
// Deletes a queued job together with what it downloaded.
const EDIT_FINAL_DELETE: &str = "GroupFinalDelete";
// Deletes a queued job to the history, keeping what it downloaded.
const EDIT_PARK_DELETE: &str = "GroupParkDelete";
// Hides a history row; NZBGet keeps the files the job left.
const EDIT_HISTORY_DELETE: &str = "HistoryDelete";
const EDIT_PAUSE: &str = "GroupPause";
const EDIT_RESUME: &str = "GroupResume";
// The text argument of `editqueue`, which none of cider's edits takes.
const EDIT_NO_ARGUMENT: &str = "";
const GROUP_LOG_LINES: u32 = 0;
// Whether `history` lists the rows NZBGet keeps hidden for duplicate checks.
const HISTORY_WITH_HIDDEN: bool = false;
const PRIORITY_NORMAL: i32 = 0;
const ADD_TO_TOP: bool = false;
const ADD_PAUSED: bool = false;
const NO_DUPE_KEY: &str = "";
const NO_DUPE_SCORE: i32 = 0;
// NZBGet's default duplicate handling, by name and score.
const DUPE_MODE_SCORE: &str = "SCORE";
const KIND_NZB: &str = "NZB";
const SETTING_DEST_DIR: &str = "DestDir";
// The JSON-RPC error code NZBGet answers a call the user's role may not make.
const RPC_ACCESS_DENIED: i64 = 401;
// The digest bytes a handle carries, as 16 hex characters.
const HANDLE_DIGEST_BYTES: usize = 8;
const HEX_DIGITS_PER_BYTE: usize = 2;
const HEX_LETTERS: RangeInclusive<u8> = b'a'..=b'f';
const HANDLE_SEPARATOR: char = ':';
const GROUP_QUEUED: &str = "QUEUED";
const GROUP_PAUSED: &str = "PAUSED";
const GROUP_DOWNLOADING: &str = "DOWNLOADING";
// The group statuses of a job NZBGet is still finishing: a queue script waiting or running, then each post-processing stage.
const GROUP_FINISHING: [&str; 13] = [
    "QS_QUEUED",
    "QS_EXECUTING",
    "PP_QUEUED",
    "LOADING_PARS",
    "VERIFYING_SOURCES",
    "REPAIRING",
    "VERIFYING_REPAIRED",
    "RENAMING",
    "UNPACKING",
    "MOVING",
    "POST_UNPACK_RENAMING",
    "EXECUTING_SCRIPT",
    "PP_FINISHED",
];
const OUTCOME_SUCCESS: &str = "SUCCESS";
const OUTCOME_WARNING: &str = "WARNING";
const OUTCOME_FAILURE: &str = "FAILURE";
const OUTCOME_DELETED: &str = "DELETED";
// The warning of a job whose files are complete but whose script failed.
const DETAIL_SCRIPT: &str = "SCRIPT";
// A job NZBGet dropped because the same NZB was already queued or kept.
const DETAIL_COPY: &str = "COPY";
// A job NZBGet dropped as a duplicate of another release.
const DETAIL_DUPE: &str = "DUPE";
// A job whose post misses more articles than its repair files can replace.
const DETAIL_HEALTH: &str = "HEALTH";
const CREDENTIALS_REFUSED: &str = "NZBGet rejected the username or password.";
const ROLE_REFUSED: &str = "NZBGet accepted the login, but this user cannot read the queue. Use the restricted or control user.";
const NZB_REFUSED: &str = "NZBGet refused the NZB: it is empty or it is not an NZB";
const NO_JOB_LISTED: &str = "NZBGet accepted the NZB but lists no job for it";
const NOT_QUEUED: &str = "NZBGet lists no queued job for this download";
const NOT_ONE_JOB: &str = "the handle is not one NZBGet job";
const EDIT_REFUSED: &str = "NZBGet refused to change the job";
const NO_DEST_DIR: &str = "NZBGet's settings name no DestDir";
const REFUSED_WITH_REASON: &str = "NZBGet refused the request:";
const UNRECOGNISED_STATUS: &str = "unrecognised NZBGet status";
const JOB_FAILED_AS: &str = "NZBGet reports the job";
const NO_JOB_TO_REMOVE: &str = "NZBGet lists no job under this handle, so nothing was removed; any files the job left stay on disk";
const STILL_FINISHING: &str =
    "NZBGet is still finishing this download; remove it again once it has finished.";
const STILL_LISTED: &str = "NZBGet still lists this download after the removal; remove it again.";
const OUTCOME_SEPARATOR: char = '/';

/// The username and password NZBGet checks on every call.
#[derive(Debug)]
pub struct NzbgetLogin {
    username: SecretString,
    password: SecretString,
}

impl NzbgetLogin {
    /// A login as `username` with `password`, neither empty.
    pub fn new(username: SecretString, password: SecretString) -> Self {
        debug_assert!(
            !username.expose().is_empty() && !password.expose().is_empty(),
            "precondition: the username and password are not empty"
        );
        Self { username, password }
    }
}

/// A configured NZBGet download client.
#[derive(Debug)]
pub struct NzbgetClient {
    id: DownloadClientId,
    name: String,
    http: Client,
    rpc_url: Url,
    login: NzbgetLogin,
    path_mappings: PathMappings,
    unmapped: UnmappedNotice,
}

impl NzbgetClient {
    /// A client for the NZBGet at `base_url`, logging in with `login`, its HTTP
    /// client carrying `egress` as its connect-time egress guard.
    ///
    /// # Errors
    /// [`DownloadError::Other`] if the HTTP client's TLS backend fails to init.
    pub fn new(
        id: DownloadClientId,
        name: String,
        base_url: &BaseUrl,
        login: NzbgetLogin,
        path_mappings: PathMappings,
        egress: EgressGuard,
    ) -> Result<Self, DownloadError> {
        http_client::no_redirect(egress).map(|http| Self {
            id,
            name,
            http,
            rpc_url: base_url.endpoint(&[RPC_SEGMENT]),
            login,
            path_mappings,
            unmapped: UnmappedNotice::default(),
        })
    }

    async fn call<T>(&self, method: &str, params: Value) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        let request = self
            .http
            .post(self.rpc_url.clone())
            .basic_auth(
                self.login.username.expose(),
                Some(self.login.password.expose()),
            )
            .json(&RpcCall { method, params });
        let response = error::send_ok(request).await.map_err(map_http_error)?;
        let reply: RpcReply = error::read_body_capped(response)
            .await
            .map_err(map_http_error)
            .and_then(|body| serde_json::from_slice(&body).map_err(nzb::decode_error))?;
        match reply.error {
            Some(refusal) => Err(self.refused(&refusal)),
            None => serde_json::from_value(reply.result).map_err(nzb::decode_error),
        }
    }

    fn refused(&self, refusal: &RpcError) -> DownloadError {
        if refusal.code == RPC_ACCESS_DENIED {
            DownloadError::AuthFailed {
                reason: ROLE_REFUSED.to_owned(),
            }
        } else {
            DownloadError::Rejected {
                reason: format!(
                    "{REFUSED_WITH_REASON} {}",
                    redact::log_excerpt(&self.strike(&refusal.message))
                ),
            }
        }
    }

    fn strike(&self, text: &str) -> String {
        let mut credentials = [self.login.username.expose(), self.login.password.expose()];
        // The longer first, so a username inside the password cannot leave the
        // password's remainder behind.
        credentials.sort_by_key(|credential| Reverse(credential.len()));
        credentials
            .iter()
            .fold(text.to_owned(), |struck, credential| {
                struck.replace(credential, SECRET_DISPLAY)
            })
    }

    fn is_managed(kind: &str, category: &str) -> bool {
        kind == KIND_NZB && category == CIDER_CATEGORY
    }

    async fn groups(&self) -> Result<Vec<QueueGroup>, DownloadError> {
        self.call(METHOD_LIST_GROUPS, json!([GROUP_LOG_LINES]))
            .await
    }

    async fn history(&self) -> Result<Vec<HistoryRow>, DownloadError> {
        self.call(METHOD_HISTORY, json!([HISTORY_WITH_HIDDEN]))
            .await
    }

    async fn locate<F>(&self, wanted: F) -> Result<Option<ListedJob>, DownloadError>
    where
        F: Fn(u32, &str) -> bool,
    {
        let queued = self
            .groups()
            .await?
            .into_iter()
            .find(|group| wanted(group.nzbid, &group.nzb_filename))
            .map(|group| ListedJob {
                list: JobList::Queue,
                nzbid: group.nzbid,
                nzb_filename: group.nzb_filename,
                status: group.status,
            });
        match queued {
            Some(job) => Ok(Some(job)),
            None => self.history().await.map(|rows| {
                rows.into_iter()
                    .find(|row| wanted(row.nzbid, &row.nzb_filename))
                    .map(|row| ListedJob {
                        list: JobList::History,
                        nzbid: row.nzbid,
                        nzb_filename: row.nzb_filename,
                        status: row.status,
                    })
            }),
        }
    }

    async fn locate_handle(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<ListedJob>, DownloadError> {
        require_one_job(handle)?;
        self.locate(|nzbid, nzb_filename| external_id(nzbid, nzb_filename) == handle.external_id)
            .await
    }

    async fn edit(&self, command: &str, nzbid: u32) -> Result<(), DownloadError> {
        let edited: bool = self
            .call(
                METHOD_EDIT_QUEUE,
                json!([command, EDIT_NO_ARGUMENT, [nzbid]]),
            )
            .await?;
        edited.then_some(()).ok_or_else(|| DownloadError::Rejected {
            reason: EDIT_REFUSED.to_owned(),
        })
    }

    async fn edit_queued(
        &self,
        command: &str,
        handle: &DownloadHandle,
    ) -> Result<(), DownloadError> {
        match self.locate_handle(handle).await? {
            Some(ListedJob {
                list: JobList::Queue,
                nzbid,
                ..
            }) => self.edit(command, nzbid).await,
            Some(ListedJob {
                list: JobList::History,
                ..
            })
            | None => Err(DownloadError::Rejected {
                reason: NOT_QUEUED.to_owned(),
            }),
        }
    }

    async fn delete(&self, deletion: Deletion, job: &ListedJob) -> Result<(), DownloadError> {
        self.edit(deletion.command(), job.nzbid).await?;
        self.confirm_removed(deletion, job).await
    }

    async fn confirm_removed(
        &self,
        deletion: Deletion,
        job: &ListedJob,
    ) -> Result<(), DownloadError> {
        // NZBGet answers a delete of a job it is finishing with `true`, then
        // ignores it and finishes the job, so only its lists say whether the
        // job went.
        self.locate(|nzbid, nzb_filename| nzbid == job.nzbid && nzb_filename == job.nzb_filename)
            .await
            .and_then(|relisted| deletion.judge(relisted))
    }

    // `DestDir` as NZBGet reports it, before the path mappings.
    async fn reported_dest_dir(&self) -> Result<PathBuf, DownloadError> {
        let settings: Vec<Setting> = self.call(METHOD_CONFIG, json!([])).await?;
        settings
            .into_iter()
            .find(|setting| setting.name == SETTING_DEST_DIR)
            .map(|setting| PathBuf::from(setting.value))
            .ok_or_else(|| DownloadError::Rejected {
                reason: NO_DEST_DIR.to_owned(),
            })
    }

    async fn dest_dir(&self) -> Result<PathBuf, DownloadError> {
        Ok(self
            .path_mappings
            .translate(&self.reported_dest_dir().await?)
            .into_owned())
    }

    fn group_item(&self, group: QueueGroup, download_paused: bool) -> QueueItem {
        let size_bytes = join_halves(group.file_size_lo, group.file_size_hi);
        let downloaded_bytes = size_bytes.saturating_sub(join_halves(
            group.remaining_size_lo,
            group.remaining_size_hi,
        ));
        QueueItem {
            handle: self.handle(group.nzbid, &group.nzb_filename),
            name: group.nzb_name,
            client: self.name.clone(),
            category: group.category,
            progress: client::transfer_progress(downloaded_bytes, size_bytes),
            state: map_group_status(&group.status, download_paused),
            size_bytes,
            downloaded_bytes,
            speed_bytes_per_sec: 0,
            eta: None,
            save_path: PathBuf::new(),
            content_path: PathBuf::new(),
        }
    }

    fn history_item(&self, row: HistoryRow) -> Option<QueueItem> {
        let size_bytes = join_halves(row.file_size_lo, row.file_size_hi);
        map_history_status(&row.status).map(|state| {
            let (downloaded_bytes, content_path) = match state {
                QueueState::Completed => (
                    size_bytes,
                    self.path_mappings
                        .translate(row.finished_dir())
                        .into_owned(),
                ),
                _ => (0, PathBuf::new()),
            };
            QueueItem {
                handle: self.handle(row.nzbid, &row.nzb_filename),
                name: row.nzb_name,
                client: self.name.clone(),
                category: row.category,
                progress: client::transfer_progress(downloaded_bytes, size_bytes),
                state,
                size_bytes,
                downloaded_bytes,
                speed_bytes_per_sec: 0,
                eta: None,
                save_path: PathBuf::new(),
                content_path,
            }
        })
    }

    fn handle(&self, nzbid: u32, nzb_filename: &str) -> DownloadHandle {
        DownloadHandle {
            client_id: self.id,
            external_id: external_id(nzbid, nzb_filename),
        }
    }
}

#[async_trait]
impl DownloadClient for NzbgetClient {
    fn id(&self) -> DownloadClientId {
        self.id
    }

    fn name(&self) -> &str {
        self.name.as_str()
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::new(DownloadClientKind::Nzbget, &self.rpc_url)
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        let upload = NzbUpload::of(request.release_url, &request.title, &request.files)?;
        let nzb_filename = format!("{}{}", upload.job.as_str(), nzb::EXTENSION);
        let added: i64 = self
            .call(
                METHOD_APPEND,
                json!([
                    nzb_filename,
                    Base64::encode_string(&upload.nzb),
                    CIDER_CATEGORY,
                    PRIORITY_NORMAL,
                    ADD_TO_TOP,
                    ADD_PAUSED,
                    NO_DUPE_KEY,
                    NO_DUPE_SCORE,
                    DUPE_MODE_SCORE,
                    []
                ]),
            )
            .await?;
        let nzbid = u32::try_from(added)
            .ok()
            .filter(|nzbid| 0 < *nzbid)
            .ok_or_else(|| DownloadError::CopyRefused {
                reason: NZB_REFUSED.to_owned(),
                fault: CopyFault::Release,
            })?;
        // The handle digests the file name as NZBGet reports it, the string
        // `queue()` digests. A job NZBGet drops as a duplicate on arrival is
        // listed only in its history.
        self.locate(|listed, _| listed == nzbid)
            .await?
            .map(|job| self.handle(job.nzbid, &job.nzb_filename))
            .ok_or_else(|| DownloadError::Rejected {
                reason: NO_JOB_LISTED.to_owned(),
            })
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        let status: ServerStatus = self.call(METHOD_STATUS, json!([])).await?;
        // The groups are read before the history: a job that finishes between
        // the two reads is then seen in both rather than in neither.
        let groups = self.groups().await?;
        let finished: Vec<QueueItem> = self
            .history()
            .await?
            .into_iter()
            .filter(|row| Self::is_managed(&row.kind, &row.category))
            .filter_map(|row| self.history_item(row))
            .collect();
        let waiting = groups
            .into_iter()
            .filter(|group| Self::is_managed(&group.kind, &group.category))
            .map(|group| self.group_item(group, status.download_paused));
        client::stamped(client::finished_first(finished, waiting), self.dest_dir()).await
    }

    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.edit_queued(EDIT_PAUSE, handle).await
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.edit_queued(EDIT_RESUME, handle).await
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        if let Some(job) = self.locate_handle(handle).await? {
            self.delete(Deletion::of(job.list, delete_files), &job)
                .await
        } else {
            tracing::warn!(
                client = self.name,
                handle = handle.external_id,
                NO_JOB_TO_REMOVE
            );
            Ok(())
        }
    }

    async fn finished_output(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        require_one_job(handle)?;
        let rows: Vec<HistoryRow> = self
            .history()
            .await?
            .into_iter()
            .filter(|row| {
                Self::is_managed(&row.kind, &row.category)
                    && map_history_status(&row.status) == Some(QueueState::Completed)
            })
            .collect();
        let is_job =
            |row: &HistoryRow| external_id(row.nzbid, &row.nzb_filename) == handle.external_id;
        match rows.iter().find(|row| is_job(row)) {
            None => Ok(None),
            Some(job) => {
                let others: Vec<&Path> = rows
                    .iter()
                    .filter(|row| !is_job(row))
                    .map(HistoryRow::finished_dir)
                    .collect();
                let output = FinishedOutput::mapped(
                    &self.path_mappings,
                    &self.reported_dest_dir().await?,
                    job.finished_dir(),
                    &others,
                );
                Ok(self.unmapped.note(&self.name, output))
            }
        }
    }

    async fn health(&self) -> Result<(), DownloadError> {
        // An add-only user may log in but not read the queue, so this read
        // proves the role that every call but an append needs.
        self.call::<IgnoredAny>(METHOD_LIST_GROUPS, json!([GROUP_LOG_LINES]))
            .await
            .map(drop)
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        self.dest_dir().await
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobList {
    Queue,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deletion {
    Final,
    Park,
    Hide,
}

impl Deletion {
    const fn of(list: JobList, delete_files: bool) -> Self {
        match list {
            JobList::Queue if delete_files => Self::Final,
            JobList::Queue => Self::Park,
            JobList::History => Self::Hide,
        }
    }

    const fn command(self) -> &'static str {
        match self {
            Self::Final => EDIT_FINAL_DELETE,
            Self::Park => EDIT_PARK_DELETE,
            Self::Hide => EDIT_HISTORY_DELETE,
        }
    }

    fn judge(self, relisted: Option<ListedJob>) -> Result<(), DownloadError> {
        match relisted {
            None => Ok(()),
            Some(ListedJob {
                list: JobList::History,
                status,
                ..
            }) if self == Self::Park && map_history_status(&status).is_none() => Ok(()),
            // The pause flag changes only the state of a group NZBGet is not
            // yet finishing.
            Some(ListedJob {
                list: JobList::Queue,
                status,
                ..
            }) if map_group_status(&status, false) == QueueState::Relocating => {
                Err(DownloadError::Rejected {
                    reason: STILL_FINISHING.to_owned(),
                })
            }
            Some(_) => Err(DownloadError::Rejected {
                reason: STILL_LISTED.to_owned(),
            }),
        }
    }
}

struct ListedJob {
    list: JobList,
    nzbid: u32,
    nzb_filename: String,
    status: String,
}

#[derive(Serialize)]
struct RpcCall<'call> {
    method: &'call str,
    params: Value,
}

#[derive(Deserialize)]
struct RpcReply {
    #[serde(default)]
    error: Option<RpcError>,
    #[serde(default)]
    result: Value,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ServerStatus {
    download_paused: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Setting {
    name: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct QueueGroup {
    #[serde(rename = "NZBID")]
    nzbid: u32,
    #[serde(rename = "NZBName")]
    nzb_name: String,
    #[serde(rename = "NZBFilename")]
    nzb_filename: String,
    kind: String,
    category: String,
    status: String,
    file_size_lo: u32,
    file_size_hi: u32,
    remaining_size_lo: u32,
    remaining_size_hi: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HistoryRow {
    #[serde(rename = "NZBID")]
    nzbid: u32,
    #[serde(rename = "NZBName")]
    nzb_name: String,
    #[serde(rename = "NZBFilename")]
    nzb_filename: String,
    kind: String,
    category: String,
    status: String,
    dest_dir: String,
    final_dir: String,
    file_size_lo: u32,
    file_size_hi: u32,
}

impl HistoryRow {
    // A post-processing script that moved the result names it in `FinalDir`.
    fn finished_dir(&self) -> &Path {
        Path::new(if self.final_dir.is_empty() {
            &self.dest_dir
        } else {
            &self.final_dir
        })
    }
}

fn map_http_error(err: HttpError) -> DownloadError {
    match err.status() {
        Some(StatusCode::UNAUTHORIZED) => DownloadError::AuthFailed {
            reason: CREDENTIALS_REFUSED.to_owned(),
        },
        // Every call goes to the one page every NZBGet has.
        Some(StatusCode::NOT_FOUND) => WrongService.into(),
        _ => DownloadError::of_http(err),
    }
}

fn external_id(nzbid: u32, nzb_filename: &str) -> String {
    let digest = Sha256::digest(nzb_filename.as_bytes());
    format!(
        "{nzbid}{HANDLE_SEPARATOR}{}",
        hex::lower(&digest[..HANDLE_DIGEST_BYTES])
    )
}

fn require_one_job(handle: &DownloadHandle) -> Result<(), DownloadError> {
    let one_job = handle
        .external_id
        .split_once(HANDLE_SEPARATOR)
        .is_some_and(|(nzbid, digest)| {
            nzbid
                .parse::<u32>()
                .is_ok_and(|parsed| 0 < parsed && parsed.to_string() == nzbid)
                && digest.len() == HANDLE_DIGEST_BYTES * HEX_DIGITS_PER_BYTE
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || HEX_LETTERS.contains(&byte))
        });
    if one_job {
        Ok(())
    } else {
        Err(DownloadError::Rejected {
            reason: NOT_ONE_JOB.to_owned(),
        })
    }
}

fn map_group_status(status: &str, download_paused: bool) -> QueueState {
    match status {
        GROUP_QUEUED | GROUP_PAUSED | GROUP_DOWNLOADING if download_paused => QueueState::Paused,
        GROUP_QUEUED => QueueState::Queued,
        GROUP_PAUSED => QueueState::Paused,
        GROUP_DOWNLOADING => QueueState::Downloading,
        finishing if GROUP_FINISHING.contains(&finishing) => QueueState::Relocating,
        other => QueueState::Errored {
            reason: format!("{UNRECOGNISED_STATUS} `{}`", redact::log_excerpt(other)),
        },
    }
}

fn map_history_status(status: &str) -> Option<QueueState> {
    let failed_as = || format!("{JOB_FAILED_AS} {}", redact::log_excerpt(status));
    match status.split_once(OUTCOME_SEPARATOR).unwrap_or((status, "")) {
        (OUTCOME_SUCCESS, _) | (OUTCOME_WARNING, DETAIL_SCRIPT) => Some(QueueState::Completed),
        (OUTCOME_FAILURE, DETAIL_HEALTH) => Some(QueueState::DeadPost {
            reason: failed_as(),
        }),
        (OUTCOME_WARNING | OUTCOME_FAILURE, _) | (OUTCOME_DELETED, DETAIL_COPY | DETAIL_DUPE) => {
            Some(QueueState::Errored {
                reason: failed_as(),
            })
        }
        (OUTCOME_DELETED, _) => None,
        _ => Some(QueueState::Errored {
            reason: format!("{UNRECOGNISED_STATUS} `{}`", redact::log_excerpt(status)),
        }),
    }
}

// A 64-bit figure NZBGet sends as its low and high 32-bit halves.
fn join_halves(low: u32, high: u32) -> u64 {
    (u64::from(high) << u32::BITS) | u64::from(low)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::{Path, PathBuf};

    use base64ct::{Base64, Encoding as _};
    use bytes::Bytes;
    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_common::redact::redact_url_for_display;
    use cider_common::settings_validation::{DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy};
    use cider_http::egress::EgressGuard;
    use cider_http::error::HttpError;
    use cider_http::test_util;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use url::Url;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::client::{
        CIDER_CATEGORY, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
        EnqueueRequest, FileSelection, QueueItem, QueueState, ReleaseUrl, WantedFiles,
    };
    use crate::finished_output::ProtectedPaths;
    use crate::path_mapping::{PathMapping, PathMappings};

    use super::{
        EDIT_REFUSED, JOB_FAILED_AS, NO_DEST_DIR, NO_JOB_LISTED, NOT_ONE_JOB, NOT_QUEUED,
        NZB_REFUSED, NzbgetClient, NzbgetLogin, STILL_FINISHING, STILL_LISTED, UNRECOGNISED_STATUS,
    };

    // The login every captured fixture was taken with.
    const USERNAME: &str = "nzbget";
    const PASSWORD: &str = "nzbget-test-password";
    const NZB: &[u8] =
        b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"></nzb>\n";
    const NZB_BASE64: &str = "PD94bWwgdmVyc2lvbj0iMS4wIj8+CjxuemIgeG1sbnM9Imh0dHA6Ly93d3cubmV3emJpbi5jb20vRFRELzIwMDMvbnpiIj48L256Yj4K";
    const PACK_NZB: &[u8] = b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n\
<file subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments></file>\n\
<file subject=\"[2/3] - &quot;b.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">b@news.example.invalid</segment></segments></file>\n\
<file subject=\"[3/3] - &quot;pack.par2&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">p@news.example.invalid</segment></segments></file>\n\
</nzb>\n";
    // `PACK_NZB` without `b.mkv` and the par2, each removed element's line end left.
    const TRIMMED_PACK_NZB: &[u8] = b"<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n\
<file subject=\"[1/3] - &quot;a.mkv&quot; yEnc (1/1)\"><segments><segment bytes=\"1\" number=\"1\">a@news.example.invalid</segment></segments></file>\n\
\n\
\n\
</nzb>\n";
    // The job `listgroups-downloading.json` lists.
    const TITLE: &str = "Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP";
    // That job's handle: its id and the first 16 hex characters of the SHA-256 of `<TITLE>.nzb`.
    const HANDLE: &str = "11:b229971d71c32687";
    const CREDENTIALS_SENTENCE: &str =
        "download client authentication failed: NZBGet rejected the username or password.";
    const ROLE_SENTENCE: &str = "download client authentication failed: NZBGet accepted the login, but this user cannot read the queue. Use the restricted or control user.";

    // `config.json`'s completed-downloads directory.
    const DEST_DIR: &str = "/downloads/completed";

    // `history-success.json`'s job that a script left in place.
    const GOOD_MOVIE: &str = "Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP";
    const GOOD_MOVIE_HANDLE: &str = "3:52af3c10282aa22d";

    // `listgroups-before-park.json`'s downloading job, which `history-after-removals.json` lists `DELETED/MANUAL` once it is parked.
    const PARKED_HANDLE: &str = "8:a693510fdd77a748";
    // `listgroups-before-final-delete.json`'s downloading job, which `history-after-removals.json` does not list.
    const FINAL_DELETED_HANDLE: &str = "9:3c907605f8968286";
    // `history-failures.json`'s `FAILURE/HEALTH` row (NZBID 14).
    const FAILED_HEALTH_HANDLE: &str = "14:7444375828b9004e";
    // `listgroups-finishing.json`'s job, running its post-processing script; `history-finished-after-park.json` lists it `SUCCESS/HEALTH`.
    const FINISHING_HANDLE: &str = "10:8174bd613eba3672";

    #[derive(Debug, PartialEq)]
    struct NamedState<'item> {
        name: &'item str,
        state: QueueState,
    }

    #[tokio::test]
    async fn enqueue_appends_base64_content_under_the_cider_category_and_release_name() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;

        let added = client_for(&server)
            .enqueue(request(release(Some(NZB)), TITLE))
            .await
            .expect("the NZB is appended");

        assert_eq!(handle(HANDLE), added);
        assert_eq!(
            vec![json!([
                format!("{TITLE}.nzb"),
                NZB_BASE64,
                CIDER_CATEGORY,
                0,
                false,
                false,
                "",
                0,
                "SCORE",
                []
            ])],
            calls(&server, "append").await,
            "the NZB's own bytes, its name and the mapped category, active"
        );
    }

    #[tokio::test]
    async fn enqueue_replaces_unsafe_characters_in_the_nzb_filename() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;

        client_for(&server)
            .enqueue(request(
                release(Some(NZB)),
                "Film/2024 {{pw}} password=x \\ Cut",
            ))
            .await
            .expect("the NZB is appended under its safe name");

        assert_eq!(
            json!("Film_2024 __pw__ password_x _ Cut.nzb"),
            calls(&server, "append").await[0][0]
        );
    }

    #[tokio::test]
    async fn enqueue_builds_the_handle_from_what_nzbget_reports() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        // NZBGet reports the job under a file name other than the one cider sent.
        serve(&server, "listgroups", renamed_group()).await;

        let added = client_for(&server)
            .enqueue(request(release(Some(NZB)), TITLE))
            .await
            .expect("the NZB is appended");

        assert_eq!(handle("11:463d763cc80a6790"), added);
    }

    #[tokio::test]
    async fn enqueue_maps_a_non_positive_id_to_rejected() {
        // Assembled: an id of zero, beside the captured `-1`.
        for refusal in [reply("append-refused.json"), result(&json!(0))] {
            let server = MockServer::start().await;
            serve(&server, "append", refusal).await;

            let err = client_for(&server)
                .enqueue(request(release(Some(NZB)), TITLE))
                .await
                .expect_err("NZBGet refused the NZB");

            assert!(
                matches!(&err, DownloadError::CopyRefused { reason, fault: crate::CopyFault::Release } if reason == NZB_REFUSED),
                "the refusal names its causes: {err:?}"
            );
            assert_eq!(
                Vec::<Value>::new(),
                calls(&server, "listgroups").await,
                "no job is looked up"
            );
        }
    }

    #[tokio::test]
    async fn enqueue_refuses_a_job_nzbget_does_not_list() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", result(&json!([]))).await;

        let err = client_for(&server)
            .enqueue(request(release(Some(NZB)), TITLE))
            .await
            .expect_err("no job carries the new id");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == NO_JOB_LISTED),
            "refused for want of the job: {err:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_refuses_an_nzb_without_content_and_non_nzb_releases() {
        let server = MockServer::builder().start().await;
        let client = client_for(&server);
        let releases = [
            release(None),
            ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned()),
            ReleaseUrl::TorrentFile {
                url: Url::parse("https://tracker.test/a.torrent").expect("url"),
                content: Some(Bytes::from_static(b"d4:infoe")),
            },
            ReleaseUrl::PeerFolder {
                peer: "peer".to_owned(),
                remote_dir: "Album".to_owned(),
            },
        ];

        for release_url in releases {
            let err = client
                .enqueue(request(release_url, TITLE))
                .await
                .expect_err("only an NZB's bytes are accepted");
            assert!(
                matches!(&err, DownloadError::Rejected { .. }),
                "refused before NZBGet is asked: {err:?}"
            );
        }
        assert_eq!(0, requests_received(&server).await, "NZBGet is never asked");
    }

    #[tokio::test]
    async fn health_passes_for_a_restricted_user() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(header(
                "authorization",
                "Basic bnpiZ2V0Om56YmdldC10ZXN0LXBhc3N3b3Jk",
            ))
            .and(body_partial_json(json!({"method": "listgroups"})))
            .respond_with(reply("listgroups-downloading.json"))
            .expect(1)
            .mount(&server)
            .await;

        client_for(&server)
            .health()
            .await
            .expect("the login reads the queue");
    }

    #[tokio::test]
    async fn wrong_credentials_read_as_the_exact_sentence() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401)
                    .insert_header("www-authenticate", "Basic realm=\"NZBGet\"")
                    .insert_header("content-type", "text/plain"),
            )
            .mount(&server)
            .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("the login is refused");

        assert!(
            matches!(err, DownloadError::AuthFailed { .. }),
            "an auth failure: {err:?}"
        );
        assert_eq!(CREDENTIALS_SENTENCE, err.to_string());
    }

    #[tokio::test]
    async fn each_status_maps_to_its_error_as_at_base() {
        for (status, verdict) in [
            (
                400,
                "download client rejected request: upstream 400 Bad Request: refused",
            ),
            (401, CREDENTIALS_SENTENCE),
            (
                403,
                "download client authentication failed: upstream 403 Forbidden: refused",
            ),
            (
                404,
                "download client error: another program answers at this address",
            ),
            (
                500,
                "download client unreachable: upstream 500 Internal Server Error: refused",
            ),
            (
                503,
                "download client unreachable: upstream 503 Service Unavailable: refused",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_string("refused"))
                .mount(&server)
                .await;

            let err = client_for(&server)
                .health()
                .await
                .expect_err("a non-success status fails the probe");

            assert_eq!(verdict, err.to_string(), "a {status} maps as at base");
        }
    }

    #[tokio::test]
    async fn an_add_only_user_reads_as_the_exact_sentence() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", reply("error-access-denied.json")).await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("the role may not read the queue");

        assert!(
            matches!(err, DownloadError::AuthFailed { .. }),
            "an auth failure: {err:?}"
        );
        assert_eq!(ROLE_SENTENCE, err.to_string());
    }

    #[test]
    fn the_test_sentences_survive_url_redaction() {
        for sentence in [CREDENTIALS_SENTENCE, ROLE_SENTENCE] {
            assert_eq!(sentence, redact_url_for_display(sentence));
        }
    }

    #[tokio::test]
    async fn a_json_rpc_error_is_mapped_not_parsed_as_a_result() {
        let server = MockServer::start().await;
        serve(
            &server,
            "append",
            reply("append-error-invalid-parameter.json"),
        )
        .await;

        let err = client_for(&server)
            .enqueue(request(release(Some(NZB)), TITLE))
            .await
            .expect_err("NZBGet answered an error");

        assert!(
            matches!(err, DownloadError::Rejected { .. }),
            "a refusal: {err:?}"
        );
        assert_eq!(
            "download client rejected request: NZBGet refused the request: Invalid parameter (Content)",
            err.to_string()
        );
        assert_eq!(
            Vec::<Value>::new(),
            calls(&server, "listgroups").await,
            "no job is looked up"
        );
    }

    #[tokio::test]
    async fn an_empty_queue_and_history_report_nothing() {
        let server = MockServer::start().await;
        serve(&server, "status", reply("status-downloading.json")).await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", result(&json!([]))).await;
        Mock::given(body_partial_json(json!({"method": "config"})))
            .respond_with(reply("config.json"))
            .expect(0)
            .mount(&server)
            .await;

        assert_eq!(Vec::<QueueItem>::new(), queue_of(&server).await);
    }

    #[tokio::test]
    async fn a_downloading_group_maps_progress_from_the_size_halves() {
        let server = MockServer::start().await;
        // The captured sizes with their high halves raised past 4 GiB: 8 GiB
        // plus 176,000 bytes, of which 4 GiB plus 158,400 remain.
        serve_lists(
            &server,
            "status-downloading.json",
            edited(
                "listgroups-downloading.json",
                &[
                    ("\"FileSizeHi\": 0", "\"FileSizeHi\": 2"),
                    ("\"RemainingSizeHi\": 0", "\"RemainingSizeHi\": 1"),
                ],
            ),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![QueueItem {
                handle: handle(HANDLE),
                name: TITLE.to_owned(),
                client: "nzbget".to_owned(),
                category: CIDER_CATEGORY.to_owned(),
                progress: 0.499,
                state: QueueState::Downloading,
                size_bytes: 8_590_110_592,
                downloaded_bytes: 4_294_984_896,
                speed_bytes_per_sec: 0,
                eta: None,
                save_path: PathBuf::from(DEST_DIR),
                content_path: PathBuf::new(),
            }],
            queue_of(&server).await
        );
    }

    #[tokio::test]
    async fn a_dead_provider_reads_as_downloading_with_nothing_downloaded() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            reply("listgroups-dead-provider.json"),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![QueueItem {
                handle: handle("28:7e83a330d7bef5f0"),
                name: "Cider.Dead.Provider.2024".to_owned(),
                client: "nzbget".to_owned(),
                category: CIDER_CATEGORY.to_owned(),
                progress: 0.0,
                state: QueueState::Downloading,
                size_bytes: 30_828,
                downloaded_bytes: 0,
                speed_bytes_per_sec: 0,
                eta: None,
                save_path: PathBuf::from(DEST_DIR),
                content_path: PathBuf::new(),
            }],
            queue_of(&server).await
        );
    }

    #[tokio::test]
    async fn a_globally_paused_daemon_reports_its_groups_paused() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-paused.json",
            reply("listgroups-paused.json"),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(TITLE, QueueState::Paused)],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn a_group_finishing_its_last_articles_under_a_pause_is_paused() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-paused.json",
            reply("listgroups-downloading.json"),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(TITLE, QueueState::Paused)],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn a_reused_nzbid_for_a_different_job_is_a_different_handle() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            renamed_group(),
            result(&json!([])),
        )
        .await;

        let handles: Vec<String> = queue_of(&server)
            .await
            .into_iter()
            .map(|item| item.handle.external_id)
            .collect();

        assert_eq!(
            vec!["11:463d763cc80a6790".to_owned()],
            handles,
            "id 11 under another file name is not the job {HANDLE} names"
        );
    }

    #[tokio::test]
    async fn a_waiting_group_is_queued() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            reply("listgroups-paused.json"),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(TITLE, QueueState::Queued)],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn a_group_paused_on_its_own_is_paused() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            edited(
                "listgroups-downloading.json",
                &[("\"Status\": \"DOWNLOADING\"", "\"Status\": \"PAUSED\"")],
            ),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(TITLE, QueueState::Paused)],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn every_post_processing_stage_reads_as_relocating() {
        for stage in [
            "QS_QUEUED",
            "QS_EXECUTING",
            "PP_QUEUED",
            "LOADING_PARS",
            "VERIFYING_SOURCES",
            "REPAIRING",
            "VERIFYING_REPAIRED",
            "RENAMING",
            "UNPACKING",
            "MOVING",
            "POST_UNPACK_RENAMING",
            "EXECUTING_SCRIPT",
            "PP_FINISHED",
        ] {
            let server = MockServer::start().await;
            serve_lists(
                &server,
                "status-downloading.json",
                edited(
                    "listgroups-unpacking.json",
                    &[(
                        "\"Status\": \"EXECUTING_SCRIPT\"",
                        &format!("\"Status\": \"{stage}\""),
                    )],
                ),
                result(&json!([])),
            )
            .await;

            assert_eq!(
                vec![named(
                    "Cider.PPSlow.Movie.2024.1080p.WEB-DL.x264-GRP",
                    QueueState::Relocating
                )],
                states(&queue_of(&server).await),
                "{stage}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_group_status_is_errored_naming_it() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            edited(
                "listgroups-downloading.json",
                &[("\"Status\": \"DOWNLOADING\"", "\"Status\": \"BOGUS\"")],
            ),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(
                TITLE,
                QueueState::Errored {
                    reason: format!("{UNRECOGNISED_STATUS} `BOGUS`"),
                }
            )],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn an_unknown_group_status_stays_errored_under_a_pause() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-paused.json",
            edited(
                "listgroups-downloading.json",
                &[("\"Status\": \"DOWNLOADING\"", "\"Status\": \"BOGUS\"")],
            ),
            result(&json!([])),
        )
        .await;

        assert_eq!(
            vec![named(
                TITLE,
                QueueState::Errored {
                    reason: format!("{UNRECOGNISED_STATUS} `BOGUS`"),
                }
            )],
            states(&queue_of(&server).await)
        );
    }

    #[tokio::test]
    async fn a_successful_job_reports_its_dest_dir() {
        let items = history_of(reply("history-success.json")).await;

        assert_eq!(
            &finished_item(
                GOOD_MOVIE_HANDLE,
                GOOD_MOVIE,
                QueueState::Completed,
                4_400,
                "/downloads/completed/cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP",
            ),
            item(&items, GOOD_MOVIE_HANDLE)
        );
    }

    #[tokio::test]
    async fn a_successful_job_reports_its_final_dir_when_a_script_moved_it() {
        let items = history_of(reply("history-success.json")).await;

        assert_eq!(
            &finished_item(
                "20:f79a866b5ed3bf12",
                "Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP",
                QueueState::Completed,
                22_015,
                "/downloads/completed/cider-moved/Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP",
            ),
            item(&items, "20:f79a866b5ed3bf12")
        );
    }

    #[tokio::test]
    async fn a_script_warning_is_completed() {
        assert_eq!(
            vec![finished_item(
                "19:9c4eb04f116032dd",
                "Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
                QueueState::Completed,
                17_610,
                "/downloads/completed/cider/Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
            )],
            history_of(reply("history-warning-script.json")).await
        );
    }

    #[tokio::test]
    async fn other_warnings_are_errored() {
        let damaged = edited(
            "history-warning-script.json",
            &[("WARNING/SCRIPT", "WARNING/DAMAGED")],
        );

        assert_eq!(
            vec![finished_item(
                "19:9c4eb04f116032dd",
                "Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
                QueueState::Errored {
                    reason: "NZBGet reports the job WARNING/DAMAGED".to_owned(),
                },
                17_610,
                "",
            )],
            history_of(damaged).await
        );
    }

    #[tokio::test]
    async fn a_job_in_both_lists_is_reported_once_from_history() {
        let server = MockServer::start().await;
        // Assembled from `listgroups-downloading.json`: its group carries the
        // id and name of `history-success.json`'s job 3.
        serve_lists(
            &server,
            "status-downloading.json",
            edited(
                "listgroups-downloading.json",
                &[(TITLE, GOOD_MOVIE), ("\"NZBID\": 11", "\"NZBID\": 3")],
            ),
            reply("history-success.json"),
        )
        .await;

        let items = queue_of(&server).await;

        let listed: Vec<&QueueItem> = items
            .iter()
            .filter(|item| item.handle.external_id == GOOD_MOVIE_HANDLE)
            .collect();
        assert_eq!(1, listed.len(), "the job is listed once: {items:?}");
        assert_eq!(
            QueueState::Completed,
            listed[0].state,
            "from its history row"
        );
    }

    #[tokio::test]
    async fn only_cider_category_nzb_rows_are_reported() {
        let server = MockServer::start().await;
        // Assembled: each captured group and history row beside a copy filed
        // under another category and a copy added from a URL.
        let with_strangers = |name: &str| {
            let rows =
                serde_json::from_str::<Value>(&fixture(name)).expect("a JSON-RPC reply")["result"]
                    .as_array()
                    .expect("a list")
                    .iter()
                    .flat_map(|row| {
                        let mut other_category = row.clone();
                        other_category["Category"] = json!("tv");
                        let mut from_url = row.clone();
                        from_url["Kind"] = json!("URL");
                        [row.clone(), other_category, from_url]
                    })
                    .collect::<Vec<Value>>();
            result(&json!(rows))
        };
        serve_lists(
            &server,
            "status-downloading.json",
            with_strangers("listgroups-downloading.json"),
            with_strangers("history-success.json"),
        )
        .await;

        let handles: Vec<String> = queue_of(&server)
            .await
            .into_iter()
            .map(|item| item.handle.external_id)
            .collect();

        assert_eq!(
            vec![
                "20:f79a866b5ed3bf12".to_owned(),
                GOOD_MOVIE_HANDLE.to_owned(),
                HANDLE.to_owned(),
            ],
            handles
        );
    }

    #[tokio::test]
    async fn every_success_is_completed() {
        for status in [
            "SUCCESS/ALL",
            "SUCCESS/UNPACK",
            "SUCCESS/PAR",
            "SUCCESS/GOOD",
            "SUCCESS/MARK",
        ] {
            let items = history_of(edited(
                "history-success.json",
                &[(
                    "\"Status\": \"SUCCESS/HEALTH\"",
                    &format!("\"Status\": \"{status}\""),
                )],
            ))
            .await;

            assert_eq!(
                QueueState::Completed,
                item(&items, GOOD_MOVIE_HANDLE).state,
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn every_failure_and_every_other_warning_is_errored_naming_its_status() {
        for status in [
            "WARNING/SPACE",
            "WARNING/PASSWORD",
            "WARNING/REPAIRABLE",
            "WARNING/HEALTH",
            "WARNING/SKIPPED",
            "FAILURE/PAR",
            "FAILURE/UNPACK",
            "FAILURE/MOVE",
            "FAILURE/BAD",
        ] {
            let items = history_of(edited(
                "history-warning-script.json",
                &[("WARNING/SCRIPT", status)],
            ))
            .await;

            assert_eq!(
                vec![named(
                    "Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
                    QueueState::Errored {
                        reason: format!("{JOB_FAILED_AS} {status}"),
                    }
                )],
                states(&items),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn a_deletion_that_is_not_a_copy_or_a_duplicate_is_not_reported() {
        let items = history_of(edited(
            "history-warning-script.json",
            &[("WARNING/SCRIPT", "DELETED/GOOD")],
        ))
        .await;

        assert_eq!(Vec::<QueueItem>::new(), items);
    }

    #[tokio::test]
    async fn a_hidden_history_row_follows_its_status() {
        for (status, expected) in [
            ("SUCCESS/HIDDEN", Some(QueueState::Completed)),
            (
                "FAILURE/HIDDEN",
                Some(QueueState::Errored {
                    reason: format!("{JOB_FAILED_AS} FAILURE/HIDDEN"),
                }),
            ),
            (
                "WARNING/HIDDEN",
                Some(QueueState::Errored {
                    reason: format!("{JOB_FAILED_AS} WARNING/HIDDEN"),
                }),
            ),
            ("DELETED/HIDDEN", None),
        ] {
            let items = history_of(edited(
                "history-warning-script.json",
                &[("WARNING/SCRIPT", status)],
            ))
            .await;

            assert_eq!(
                expected.into_iter().collect::<Vec<QueueState>>(),
                items
                    .into_iter()
                    .map(|listed| listed.state)
                    .collect::<Vec<QueueState>>(),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_history_status_is_errored_naming_it() {
        let items = history_of(edited(
            "history-warning-script.json",
            &[("WARNING/SCRIPT", "BOGUS/ALL")],
        ))
        .await;

        assert_eq!(
            vec![named(
                "Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
                QueueState::Errored {
                    reason: format!("{UNRECOGNISED_STATUS} `BOGUS/ALL`"),
                }
            )],
            states(&items)
        );
    }

    #[tokio::test]
    async fn failed_jobs_carry_their_status_and_no_progress() {
        let items = history_of(reply("history-failures.json")).await;

        for (external_id, name, state, size_bytes) in [
            (
                "14:7444375828b9004e",
                "Cider.Missing.Movie.2024.1080p.WEB-DL.x264-GRP",
                QueueState::DeadPost {
                    reason: "NZBGet reports the job FAILURE/HEALTH".to_owned(),
                },
                4_400,
            ),
            (
                "15:19c5b7597e743009",
                "Cider.Bad.Scan.2024",
                QueueState::Errored {
                    reason: "NZBGet reports the job FAILURE/SCAN".to_owned(),
                },
                0,
            ),
        ] {
            assert_eq!(
                &finished_item(external_id, name, state, size_bytes, ""),
                item(&items, external_id)
            );
        }
    }

    #[tokio::test]
    async fn only_a_failed_health_check_names_a_dead_post() {
        for (status, dead_post) in [
            ("FAILURE/HEALTH", true),
            ("FAILURE/PAR", false),
            ("FAILURE/UNPACK", false),
            ("FAILURE/BAD", false),
            ("WARNING/HEALTH", false),
            ("WARNING/DAMAGED", false),
        ] {
            let items = history_of(edited(
                "history-warning-script.json",
                &[("WARNING/SCRIPT", status)],
            ))
            .await;

            let reason = format!("{JOB_FAILED_AS} {status}");
            assert_eq!(
                vec![named(
                    "Cider.ScriptFail.Movie.2024.1080p.WEB-DL.x264-GRP",
                    if dead_post {
                        QueueState::DeadPost { reason }
                    } else {
                        QueueState::Errored { reason }
                    }
                )],
                states(&items)
            );
        }
    }

    #[tokio::test]
    async fn duplicate_rejections_are_errored() {
        let items = history_of(reply("history-failures.json")).await;

        for (external_id, name, status, size_bytes) in [
            ("16:52af3c10282aa22d", GOOD_MOVIE, "DELETED/DUPE", 8_800),
            (
                "17:0802bdc62ed28684",
                "Cider.PP.Movie.2024.1080p.WEB-DL.x264-GRP",
                "DELETED/COPY",
                4_400,
            ),
        ] {
            assert_eq!(
                &finished_item(
                    external_id,
                    name,
                    QueueState::Errored {
                        reason: format!("NZBGet reports the job {status}"),
                    },
                    size_bytes,
                    "",
                ),
                item(&items, external_id)
            );
        }
    }

    #[tokio::test]
    async fn an_operator_deletion_is_not_reported() {
        let handles: Vec<String> = history_of(reply("history-failures.json"))
            .await
            .into_iter()
            .map(|item| item.handle.external_id)
            .collect();

        // The three `DELETED/MANUAL` rows (jobs 13, 11 and 6) are left out.
        assert_eq!(
            vec![
                "17:0802bdc62ed28684".to_owned(),
                "14:7444375828b9004e".to_owned(),
                "16:52af3c10282aa22d".to_owned(),
                "15:19c5b7597e743009".to_owned(),
                "9:0565f82aafdffb75".to_owned(),
                "4:efd0e806bd00cd3a".to_owned(),
            ],
            handles
        );
    }

    #[tokio::test]
    async fn enqueue_finds_a_job_nzbget_dropped_as_a_duplicate_in_its_history() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(16)).await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", reply("history-failures.json")).await;

        let added = client_for(&server)
            .enqueue(request(release(Some(NZB)), GOOD_MOVIE))
            .await
            .expect("the NZB is appended");

        assert_eq!(handle("16:52af3c10282aa22d"), added);
    }

    #[tokio::test]
    async fn remove_with_files_final_deletes_a_queued_group() {
        let server = MockServer::start().await;
        serve_once(
            &server,
            "listgroups",
            reply("listgroups-before-final-delete.json"),
        )
        .await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", reply("history-after-removals.json")).await;
        expect_edit(&server, "GroupFinalDelete", 9, 1).await;

        client_for(&server)
            .remove(&handle(FINAL_DELETED_HANDLE), true)
            .await
            .expect("the job is deleted with its files and NZBGet lists it nowhere");

        assert_eq!(1, calls(&server, "editqueue").await.len(), "one edit");
    }

    #[tokio::test]
    async fn a_park_delete_keeps_the_files_when_asked() {
        // A parked job stays in NZBGet's history as deleted by hand.
        let server = MockServer::start().await;
        serve_once(&server, "listgroups", reply("listgroups-before-park.json")).await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", reply("history-after-removals.json")).await;
        expect_edit(&server, "GroupParkDelete", 8, 1).await;

        client_for(&server)
            .remove(&handle(PARKED_HANDLE), false)
            .await
            .expect("the job is parked, its files kept");

        assert_eq!(1, calls(&server, "editqueue").await.len(), "one edit");
    }

    #[tokio::test]
    async fn a_delete_nzbget_acknowledges_while_finishing_the_job_is_refused() {
        // NZBGet answers a delete of a job it is finishing with `true`, keeps
        // the job listed and finishes it.
        for (groups, delete_files, command) in [
            (reply("listgroups-finishing.json"), false, "GroupParkDelete"),
            (reply("listgroups-finishing.json"), true, "GroupFinalDelete"),
            // Assembled: the same job while NZBGet renames its files.
            (
                edited(
                    "listgroups-finishing.json",
                    &[("\"EXECUTING_SCRIPT\"", "\"RENAMING\"")],
                ),
                false,
                "GroupParkDelete",
            ),
        ] {
            let server = MockServer::start().await;
            serve(&server, "listgroups", groups).await;
            expect_edit(&server, command, 10, 1).await;

            let err = client_for(&server)
                .remove(&handle(FINISHING_HANDLE), delete_files)
                .await
                .expect_err("NZBGet still lists the job");

            assert!(
                matches!(&err, DownloadError::Rejected { reason } if reason == STILL_FINISHING),
                "{command} of a finishing job is refused: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_job_nzbget_finished_instead_of_deleting_is_refused() {
        let server = MockServer::start().await;
        serve_once(&server, "listgroups", reply("listgroups-finishing.json")).await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(
            &server,
            "history",
            reply("history-finished-after-park.json"),
        )
        .await;
        expect_edit(&server, "GroupParkDelete", 10, 1).await;

        let err = client_for(&server)
            .remove(&handle(FINISHING_HANDLE), false)
            .await
            .expect_err("NZBGet lists the job as a success");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == STILL_LISTED),
            "refused: {err:?}"
        );
    }

    #[tokio::test]
    async fn remove_hides_a_history_row_either_way_and_never_final_deletes() {
        for delete_files in [true, false] {
            let server = MockServer::start().await;
            serve(&server, "listgroups", result(&json!([]))).await;
            serve_once(
                &server,
                "history",
                reply("history-finished-after-park.json"),
            )
            .await;
            serve(&server, "history", reply("history-after-removals.json")).await;
            expect_edit(&server, "HistoryDelete", 10, 1).await;

            client_for(&server)
                .remove(&handle(FINISHING_HANDLE), delete_files)
                .await
                .expect("the history row is hidden");

            assert_eq!(
                1,
                calls(&server, "editqueue").await.len(),
                "only the hide, whether or not files were to go"
            );
        }
    }

    #[tokio::test]
    async fn a_finished_job_s_completed_folder_is_deleted_inside_the_mapped_dest_dir() {
        // `HistoryDelete` keeps a finished job's files, so cider deletes the
        // completed folder itself.
        let downloads = TempDir::new().expect("downloads");
        let folder = downloads
            .path()
            .join("cider/Cider.Finishing.Show.S01E03.1080p.WEB-DL.x264-GRP");
        std::fs::create_dir_all(&folder).expect("job folder");
        std::fs::write(folder.join("episode.mkv"), b"episode").expect("job file");
        let server = MockServer::start().await;
        serve(&server, "config", reply("config.json")).await;
        serve(
            &server,
            "history",
            reply("history-finished-after-park.json"),
        )
        .await;

        client_mapped_to(&server, downloads.path())
            .finished_output(&handle(FINISHING_HANDLE))
            .await
            .expect("the history reads")
            .expect("the completed job lies under the client's mapping")
            .delete(ProtectedPaths::new(Vec::new()))
            .await
            .expect("the completed folder is deleted");

        assert!(!folder.exists(), "the completed folder is gone");
    }

    #[tokio::test]
    async fn a_job_no_mapping_translates_or_no_success_row_lists_no_output() {
        let server = MockServer::start().await;
        serve(&server, "config", reply("config.json")).await;
        serve(
            &server,
            "history",
            reply("history-finished-after-park.json"),
        )
        .await;
        let failures = MockServer::start().await;
        serve(&failures, "config", reply("config.json")).await;
        serve(&failures, "history", reply("history-failures.json")).await;
        let downloads = TempDir::new().expect("downloads");

        let outputs = [
            client_for(&server)
                .finished_output(&handle(FINISHING_HANDLE))
                .await
                .expect("the history reads"),
            client_mapped_to(&failures, downloads.path())
                .finished_output(&handle(FAILED_HEALTH_HANDLE))
                .await
                .expect("the history reads"),
        ];

        assert!(outputs.iter().all(Option::is_none), "{outputs:?}");
    }

    #[tokio::test]
    async fn a_downloading_group_nzbget_still_lists_is_refused_without_naming_a_finish() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", reply("listgroups-before-park.json")).await;
        expect_edit(&server, "GroupParkDelete", 8, 1).await;

        let err = client_for(&server)
            .remove(&handle(PARKED_HANDLE), false)
            .await
            .expect_err("NZBGet still lists the group");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == STILL_LISTED),
            "a still-listed group NZBGet is not finishing is refused neutrally: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_row_deleted_by_hand_counts_as_removed_only_after_a_park() {
        // Assembled from the park's captures: NZBGet's final delete and hide
        // leave no row, so a `DELETED/MANUAL` row after either is NZBGet
        // still listing the job.
        let final_delete = MockServer::start().await;
        serve_once(
            &final_delete,
            "listgroups",
            reply("listgroups-before-park.json"),
        )
        .await;
        serve(&final_delete, "listgroups", result(&json!([]))).await;
        serve(
            &final_delete,
            "history",
            reply("history-after-removals.json"),
        )
        .await;
        expect_edit(&final_delete, "GroupFinalDelete", 8, 1).await;
        let hide = MockServer::start().await;
        serve(&hide, "listgroups", result(&json!([]))).await;
        serve(&hide, "history", reply("history-after-removals.json")).await;
        expect_edit(&hide, "HistoryDelete", 8, 1).await;

        let outcomes = [
            client_for(&final_delete)
                .remove(&handle(PARKED_HANDLE), true)
                .await,
            client_for(&hide).remove(&handle(PARKED_HANDLE), true).await,
        ];

        for outcome in outcomes {
            assert!(
                matches!(&outcome, Err(DownloadError::Rejected { reason }) if reason == STILL_LISTED),
                "a row deleted by hand after a final delete or a hide is refused: {outcome:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_history_row_nzbget_still_lists_after_the_hide_is_refused() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(
            &server,
            "history",
            reply("history-finished-after-park.json"),
        )
        .await;
        expect_edit(&server, "HistoryDelete", 10, 1).await;

        let err = client_for(&server)
            .remove(&handle(FINISHING_HANDLE), true)
            .await
            .expect_err("NZBGet still lists the row");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == STILL_LISTED),
            "refused: {err:?}"
        );
    }

    #[tokio::test]
    async fn the_handle_survives_a_reused_nzbid() {
        let server = MockServer::start().await;
        // Job 11 is gone and NZBGet gave its id to another job.
        serve(&server, "listgroups", renamed_group()).await;
        serve(&server, "history", result(&json!([]))).await;
        let client = client_for(&server);

        client
            .remove(&handle(HANDLE), true)
            .await
            .expect("nothing is left to remove");
        let err = client
            .pause(&handle(HANDLE))
            .await
            .expect_err("no queued job carries the handle");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == NOT_QUEUED),
            "refused: {err:?}"
        );
        assert_eq!(
            Vec::<Value>::new(),
            calls(&server, "editqueue").await,
            "the job now holding id 11 is never touched"
        );
    }

    #[tokio::test]
    async fn a_handle_that_is_not_one_job_is_refused_without_a_request() {
        let server = MockServer::builder().start().await;
        let client = client_for(&server);
        let two_jobs = format!("{HANDLE},{HANDLE}");
        for selector in [
            "all",
            two_jobs.as_str(),
            "",
            "11",
            "11:",
            "x:b229971d71c32687",
            "0:b229971d71c32687",
            "+11:b229971d71c32687",
            "011:b229971d71c32687",
            "4294967296:b229971d71c32687",
            "11:b229971d71c3268",
            "11:b229971d71c326870",
            "11:B229971D71C32687",
            "11:g229971d71c32687",
        ] {
            let selector_handle = handle(selector);
            let outcomes = [
                client.remove(&selector_handle, true).await,
                client.pause(&selector_handle).await,
                client.resume(&selector_handle).await,
            ];
            for outcome in outcomes {
                assert!(
                    matches!(&outcome, Err(DownloadError::Rejected { reason }) if reason == NOT_ONE_JOB),
                    "{selector:?} is refused as not one job: {outcome:?}"
                );
            }
        }
        assert_eq!(0, requests_received(&server).await, "NZBGet is never asked");
    }

    #[tokio::test]
    async fn pause_and_resume_edit_the_group() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;
        expect_edit(&server, "GroupPause", 11, 1).await;
        expect_edit(&server, "GroupResume", 11, 1).await;
        let client = client_for(&server);

        client.pause(&handle(HANDLE)).await.expect("the job pauses");
        client
            .resume(&handle(HANDLE))
            .await
            .expect("the job resumes");
    }

    #[tokio::test]
    async fn pausing_a_finished_job_is_refused() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", result(&json!([]))).await;
        serve(&server, "history", reply("history-success.json")).await;

        let err = client_for(&server)
            .pause(&handle(GOOD_MOVIE_HANDLE))
            .await
            .expect_err("a finished job cannot pause");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == NOT_QUEUED),
            "refused: {err:?}"
        );
        assert_eq!(Vec::<Value>::new(), calls(&server, "editqueue").await);
    }

    #[tokio::test]
    async fn an_edit_nzbget_refuses_is_rejected() {
        let server = MockServer::start().await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;
        // Assembled: NZBGet answers an edit it did not apply with `false`.
        serve(&server, "editqueue", result(&json!(false))).await;

        let err = client_for(&server)
            .remove(&handle(HANDLE), true)
            .await
            .expect_err("NZBGet refused the edit");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == EDIT_REFUSED),
            "refused: {err:?}"
        );
    }

    #[tokio::test]
    async fn an_only_enqueue_appends_the_trimmed_nzb() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;

        client_for(&server)
            .enqueue(only("a.mkv"))
            .await
            .expect("the trimmed NZB is appended");

        let appended: Vec<Vec<u8>> = calls(&server, "append")
            .await
            .iter()
            .filter_map(|params| params[1].as_str())
            .map(|content| Base64::decode_vec(content).expect("the content is base64"))
            .collect();
        assert_eq!(
            vec![TRIMMED_PACK_NZB.to_vec()],
            appended,
            "the appended content is the NZB holding the chosen file alone"
        );
    }

    #[tokio::test]
    async fn two_only_enqueues_of_one_post_send_different_job_names() {
        let server = MockServer::start().await;
        serve(&server, "append", appended(11)).await;
        serve(&server, "listgroups", reply("listgroups-downloading.json")).await;
        let client = client_for(&server);

        for file in ["a.mkv", "b.mkv"] {
            client
                .enqueue(only(file))
                .await
                .expect("each trimmed NZB is appended");
        }

        let names: Vec<String> = calls(&server, "append")
            .await
            .iter()
            .filter_map(|params| params[0].as_str().map(str::to_owned))
            .collect();
        let prefix = format!("{TITLE} [");
        assert_eq!(
            (2, true, true),
            (
                names.len(),
                names
                    .iter()
                    .all(|name| name.starts_with(&prefix) && name.ends_with("].nzb")),
                names.first() != names.last(),
            ),
            "each selection's job carries its own name, so NZBGet never takes it for a \
             duplicate: {names:?}"
        );
    }

    #[tokio::test]
    async fn an_only_enqueue_naming_a_file_the_nzb_lacks_is_refused_before_any_request() {
        let server = MockServer::builder().start().await;

        let err = client_for(&server)
            .enqueue(only("c.mkv"))
            .await
            .expect_err("the NZB lists no c.mkv");

        assert!(
            matches!(
                &err,
                DownloadError::CopyRefused {
                    fault: crate::CopyFault::Release,
                    ..
                }
            ),
            "the copy is refused: {err:?}"
        );
        assert_eq!(0, requests_received(&server).await, "NZBGet is never asked");
    }

    #[tokio::test]
    async fn default_save_path_is_the_translated_dest_dir() {
        let server = MockServer::start().await;
        serve(&server, "config", reply("config.json")).await;

        assert_eq!(
            PathBuf::from("/mnt/nzbget/completed"),
            mapped_client(&server)
                .default_save_path()
                .await
                .expect("the path reads")
        );
    }

    #[tokio::test]
    async fn settings_without_a_dest_dir_are_refused() {
        let server = MockServer::start().await;
        serve(&server, "config", result(&json!([]))).await;

        let err = client_for(&server)
            .default_save_path()
            .await
            .expect_err("no DestDir is set");

        assert!(
            matches!(&err, DownloadError::Rejected { reason } if reason == NO_DEST_DIR),
            "refused: {err:?}"
        );
    }

    #[tokio::test]
    async fn save_and_content_paths_cross_the_path_mappings() {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            result(&json!([])),
            reply("history-success.json"),
        )
        .await;

        let items = mapped_client(&server)
            .queue()
            .await
            .expect("the queue reads");

        let listed = item(&items, GOOD_MOVIE_HANDLE);
        assert_eq!(PathBuf::from("/mnt/nzbget/completed"), listed.save_path);
        assert_eq!(
            PathBuf::from(
                "/mnt/nzbget/completed/cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP"
            ),
            listed.content_path
        );
    }

    #[tokio::test]
    async fn a_json_rpc_error_never_repeats_the_login() {
        let server = MockServer::start().await;
        serve(
            &server,
            "listgroups",
            ResponseTemplate::new(200).set_body_json(json!({
                "version": "1.1",
                "error": {
                    "name": "JSONRPCError",
                    "code": 2,
                    "message": format!("{USERNAME} may not use {PASSWORD}")
                }
            })),
        )
        .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("NZBGet refused");

        assert_eq!(
            "download client rejected request: NZBGet refused the request: <redacted> may not use <redacted>",
            err.to_string()
        );
    }

    #[tokio::test]
    async fn the_password_never_reaches_an_error() {
        let echoes = [
            ResponseTemplate::new(500).set_body_string(format!("crashed handling {PASSWORD}")),
            ResponseTemplate::new(403).set_body_string(format!("denied for {PASSWORD}")),
            ResponseTemplate::new(400).set_body_string(format!("bad request {PASSWORD}")),
            ResponseTemplate::new(200).set_body_json(json!({
                "version": "1.1",
                "error": {"name": "JSONRPCError", "code": 2, "message": format!("bad login {PASSWORD}")}
            })),
        ];
        let mut errors = Vec::new();
        for echo in echoes {
            let server = MockServer::start().await;
            serve(&server, "listgroups", echo).await;
            errors.push(
                client_for(&server)
                    .health()
                    .await
                    .expect_err("the call fails"),
            );
        }
        let unreachable = NzbgetClient::new(
            DownloadClientId::new(1),
            "nzbget".to_owned(),
            &BaseUrl::parse("http://127.0.0.1:1").expect("url"),
            NzbgetLogin::new(SecretString::new(USERNAME), SecretString::new(PASSWORD)),
            PathMappings::default(),
            test_util::open_egress(),
        )
        .expect("the client builds");
        errors.push(unreachable.health().await.expect_err("nothing listens"));

        assert!(
            matches!(
                errors.as_slice(),
                [
                    DownloadError::Unreachable { .. },
                    DownloadError::AuthFailed { .. },
                    DownloadError::Rejected { .. },
                    DownloadError::Rejected { .. },
                    DownloadError::Unreachable { .. },
                ]
            ),
            "each failure keeps its kind: {errors:?}"
        );
        for err in errors {
            let rendered = format!("{err} {err:?}");
            assert!(
                !rendered.contains(PASSWORD),
                "the password is struck: {rendered}"
            );
        }
    }

    #[tokio::test]
    async fn basic_auth_is_set_per_request_not_as_a_default_header() {
        const CREDENTIALS: &str = "bnpiZ2V0Om56YmdldC10ZXN0LXBhc3N3b3Jk";
        let server = MockServer::start().await;
        serve(
            &server,
            "listgroups",
            ResponseTemplate::new(500).set_body_string(format!("echo: Basic {CREDENTIALS}")),
        )
        .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("NZBGet fails");

        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(CREDENTIALS),
            "the credentials the request carried are struck from its echo: {rendered}"
        );
    }

    #[tokio::test]
    async fn the_client_debug_never_shows_the_password() {
        let server = MockServer::builder().start().await;

        let rendered = format!("{:?}", client_for(&server));

        assert!(
            !rendered.contains(PASSWORD),
            "the password is hidden: {rendered}"
        );
    }

    #[tokio::test]
    async fn a_redirect_is_never_followed() {
        let server = MockServer::start().await;
        serve(
            &server,
            "listgroups",
            ResponseTemplate::new(302).insert_header("location", "/elsewhere"),
        )
        .await;
        Mock::given(path("/elsewhere"))
            .respond_with(reply("listgroups-downloading.json"))
            .expect(0)
            .mount(&server)
            .await;

        let err = client_for(&server)
            .health()
            .await
            .expect_err("the redirect is not followed");

        assert!(
            matches!(
                &err,
                DownloadError::Unreachable { source: HttpError::Upstream { status, .. } }
                    if status.as_u16() == 302
            ),
            "the 3xx is returned as a failure: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_redirect_to_the_metadata_address_is_refused_even_opted_in() {
        let server = MockServer::start().await;
        serve(
            &server,
            "listgroups",
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/latest/meta-data"),
        )
        .await;
        let client = guarded_client(
            &server,
            PathMappings::default(),
            EgressGuard::for_policy(EgressPolicy::new(true), DOWNLOAD_CLIENT_URL_LABEL),
        );

        let err = client.health().await.expect_err("the hop is refused");

        assert!(
            matches!(
                &err,
                DownloadError::Unreachable { source: HttpError::Upstream { status, .. } }
                    if status.as_u16() == 302
            ),
            "the metadata address is never dialled: {err:?}"
        );
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/nzbget/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("the fixture reads")
    }

    fn reply(name: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(fixture(name), "application/json")
    }

    fn result(result: &Value) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(json!({"version": "1.1", "id": 1, "result": result}))
    }

    fn edited(name: &str, edits: &[(&str, &str)]) -> ResponseTemplate {
        let body = edits
            .iter()
            .fold(fixture(name), |body, (from, to)| body.replace(from, to));
        ResponseTemplate::new(200).set_body_raw(body, "application/json")
    }

    fn appended(nzbid: u32) -> ResponseTemplate {
        edited(
            "append-ok.json",
            &[("\"result\": 3", &format!("\"result\": {nzbid}"))],
        )
    }

    fn client_for(server: &MockServer) -> NzbgetClient {
        client_with(server, PathMappings::default())
    }

    fn client_with(server: &MockServer, path_mappings: PathMappings) -> NzbgetClient {
        guarded_client(server, path_mappings, test_util::open_egress())
    }

    fn guarded_client(
        server: &MockServer,
        path_mappings: PathMappings,
        egress: EgressGuard,
    ) -> NzbgetClient {
        NzbgetClient::new(
            DownloadClientId::new(1),
            "nzbget".to_owned(),
            &BaseUrl::parse(&server.uri()).expect("server url"),
            NzbgetLogin::new(SecretString::new(USERNAME), SecretString::new(PASSWORD)),
            path_mappings,
            egress,
        )
        .expect("the client builds")
    }

    fn release(content: Option<&'static [u8]>) -> ReleaseUrl {
        ReleaseUrl::NzbFile {
            url: Url::parse("https://indexer.test/getnzb/1.nzb").expect("url"),
            content: content.map(Bytes::from_static),
        }
    }

    fn request(release_url: ReleaseUrl, title: &str) -> EnqueueRequest {
        EnqueueRequest {
            release_url,
            title: title.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        }
    }

    fn only(name: &str) -> EnqueueRequest {
        EnqueueRequest {
            files: FileSelection::Only(WantedFiles::one(name.to_owned())),
            ..request(release(Some(PACK_NZB)), TITLE)
        }
    }

    fn handle(external_id: &str) -> DownloadHandle {
        DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: external_id.to_owned(),
        }
    }

    async fn serve(server: &MockServer, rpc_method: &str, template: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_partial_json(json!({"method": rpc_method})))
            .respond_with(template)
            .mount(server)
            .await;
    }

    // A client whose `DestDir` (`/downloads/completed` in `config.json`) maps to `downloads`.
    fn client_mapped_to(server: &MockServer, downloads: &Path) -> NzbgetClient {
        client_with(
            server,
            PathMappings::new(vec![PathMapping::new(
                "/downloads/completed".to_owned(),
                host(downloads),
            )]),
        )
    }

    fn host(path: &Path) -> String {
        path.to_str().expect("utf-8 temp dir").to_owned()
    }

    async fn serve_once(server: &MockServer, rpc_method: &str, template: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_partial_json(json!({"method": rpc_method})))
            .respond_with(template)
            .up_to_n_times(1)
            .mount(server)
            .await;
    }

    async fn calls(server: &MockServer, rpc_method: &str) -> Vec<Value> {
        server
            .received_requests()
            .await
            .expect("requests are recorded")
            .iter()
            .map(|received| {
                serde_json::from_slice::<Value>(&received.body).expect("a JSON-RPC call")
            })
            .filter(|call| call["method"] == rpc_method)
            .map(|call| call["params"].clone())
            .collect()
    }

    // `listgroups-downloading.json` with its job reported under another file name, which the handle `11:463d763cc80a6790` digests.
    fn renamed_group() -> ResponseTemplate {
        edited(
            "listgroups-downloading.json",
            &[(
                &format!("\"NZBFilename\": \"{TITLE}.nzb\""),
                "\"NZBFilename\": \"Cider.Long.Show.S01E01.nzb\"",
            )],
        )
    }

    async fn requests_received(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("requests are recorded")
            .len()
    }

    async fn serve_lists(
        server: &MockServer,
        status: &str,
        groups: ResponseTemplate,
        history: ResponseTemplate,
    ) {
        serve(server, "status", reply(status)).await;
        serve(server, "listgroups", groups).await;
        serve(server, "history", history).await;
        serve(server, "config", reply("config.json")).await;
    }

    async fn queue_of(server: &MockServer) -> Vec<QueueItem> {
        client_for(server).queue().await.expect("the queue reads")
    }

    fn states(items: &[QueueItem]) -> Vec<NamedState<'_>> {
        items
            .iter()
            .map(|item| named(item.name.as_str(), item.state.clone()))
            .collect()
    }

    fn named(name: &str, state: QueueState) -> NamedState<'_> {
        NamedState { name, state }
    }

    fn finished_item(
        external_id: &str,
        name: &str,
        state: QueueState,
        size_bytes: u64,
        content_path: &str,
    ) -> QueueItem {
        let failed = matches!(
            state,
            QueueState::Errored { .. } | QueueState::DeadPost { .. }
        );
        QueueItem {
            handle: handle(external_id),
            name: name.to_owned(),
            client: "nzbget".to_owned(),
            category: CIDER_CATEGORY.to_owned(),
            progress: if failed || size_bytes == 0 { 0.0 } else { 1.0 },
            state,
            size_bytes,
            downloaded_bytes: if failed { 0 } else { size_bytes },
            speed_bytes_per_sec: 0,
            eta: None,
            save_path: PathBuf::from(DEST_DIR),
            content_path: PathBuf::from(content_path),
        }
    }

    async fn history_of(history: ResponseTemplate) -> Vec<QueueItem> {
        let server = MockServer::start().await;
        serve_lists(
            &server,
            "status-downloading.json",
            result(&json!([])),
            history,
        )
        .await;
        queue_of(&server).await
    }

    fn item<'items>(items: &'items [QueueItem], external_id: &str) -> &'items QueueItem {
        items
            .iter()
            .find(|item| item.handle.external_id == external_id)
            .unwrap_or_else(|| panic!("job {external_id} is listed in {items:?}"))
    }

    async fn expect_edit(server: &MockServer, command: &str, nzbid: u32, count: u64) {
        // Assembled: NZBGet answers an edit it applied with `true`.
        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_partial_json(
                json!({"method": "editqueue", "params": [command, "", [nzbid]]}),
            ))
            .respond_with(result(&json!(true)))
            .expect(count)
            .mount(server)
            .await;
    }

    fn mapped_client(server: &MockServer) -> NzbgetClient {
        client_with(
            server,
            PathMappings::new(vec![PathMapping::new(
                "/downloads".to_owned(),
                "/mnt/nzbget".to_owned(),
            )]),
        )
    }
}
