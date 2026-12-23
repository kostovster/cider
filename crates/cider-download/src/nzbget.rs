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
mod test;
