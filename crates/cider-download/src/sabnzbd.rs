// The API key never appears in an error, a log line or a `Debug`, and no redirect is ever followed.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_common::base_url::BaseUrl;
use cider_common::config::{SECRET_DISPLAY, SecretString};
use cider_common::redact;
use cider_core::DownloadClientKind;
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use reqwest::multipart::{Form, Part};
use reqwest::{Body, Client, RequestBuilder, StatusCode};
use serde::de::{DeserializeOwned, Error as _, IgnoredAny};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::Url;

use crate::client::{
    self, CIDER_CATEGORY, CopyFault, DownloadClient, DownloadClientId, DownloadError,
    DownloadHandle, EnqueueRequest, JobName, NetworkSession, QueueItem, QueueState, WrongService,
};
use crate::endpoint::ClientEndpoint;
use crate::factory::CategoryWrites;
use crate::finished_output::{FinishedOutput, UnmappedNotice};
use crate::http_client;
use crate::nzb::{self, NzbUpload};
use crate::path_mapping::PathMappings;

const SAB_LIST_LIMIT: &str = "200";
const API_SEGMENT: &str = "api";
const PARAM_MODE: &str = "mode";
const PARAM_OUTPUT: &str = "output";
const PARAM_APIKEY: &str = "apikey";
const PARAM_CATEGORY: &str = "cat";
const PARAM_LIMIT: &str = "limit";
const PARAM_NAME: &str = "name";
const PARAM_VALUE: &str = "value";
const PARAM_DELETE_FILES: &str = "del_files";
const PARAM_JOB_IDS: &str = "nzo_ids";
const PARAM_JOB_NAME: &str = "nzbname";
const PARAM_SECTION: &str = "section";
const PARAM_DIR: &str = "dir";
const PARAM_POST_PROCESSING: &str = "pp";
const PARAM_SKIP_DASHBOARD: &str = "skip_dashboard";
const OUTPUT_JSON: &str = "json";
const MODE_ADD_FILE: &str = "addfile";
const MODE_QUEUE: &str = "queue";
const MODE_HISTORY: &str = "history";
const MODE_GET_CATEGORIES: &str = "get_cats";
const MODE_SET_CONFIG: &str = "set_config";
const MODE_FULL_STATUS: &str = "fullstatus";
const ACTION_DELETE: &str = "delete";
const ACTION_PAUSE: &str = "pause";
const ACTION_RESUME: &str = "resume";
const SECTION_CATEGORIES: &str = "categories";
// Post-processing of a created category: repair, unpack, then delete the archives.
const POST_PROCESSING_UNPACK_AND_DELETE: &str = "3";
const FLAG_ON: &str = "1";
const FLAG_OFF: &str = "0";
const HEALTH_LIST_LIMIT: &str = "1";
// The multipart field SABnzbd reads an uploaded NZB from.
const UPLOAD_FIELD: &str = "name";
// The reply field a refusal sets to `false`.
const REPLY_STATUS: &str = "status";
// The reply field a refusal names its reason in.
const REPLY_ERROR: &str = "error";
const BYTES_PER_MEGABYTE: u64 = 1_048_576;
const DECIMAL_BASE: u64 = 10;
const DECIMAL_POINT: char = '.';
// Seconds per field of a `[days:]hours:minutes:seconds` time, last field first.
const TIMELEFT_FIELD_SECONDS: [u64; 4] = [1, 60, 3_600, 86_400];
const TIMELEFT_SEPARATOR: char = ':';
const STATUS_QUEUED: &str = "Queued";
const STATUS_PAUSED: &str = "Paused";
const STATUS_DOWNLOADING: &str = "Downloading";
const STATUS_FETCHING: &str = "Fetching";
const STATUS_CHECKING: &str = "Checking";
const STATUS_PROPAGATING: &str = "Propagating";
// A slot still fetching its NZB from an address.
const STATUS_GRABBING: &str = "Grabbing";
const STATUS_COMPLETED: &str = "Completed";
const STATUS_FAILED: &str = "Failed";
// The prefix of a job id an older SABnzbd minted.
const LEGACY_NZO_PREFIX: &str = "SABnzbd_nzo_";
const UUID_GROUP_LENGTHS: [usize; 5] = [8, 4, 4, 4, 12];
const UUID_SEPARATOR: char = '-';
const UUID_HEX_LETTERS: RangeInclusive<u8> = b'a'..=b'f';
// SABnzbd's 403 body for a missing or wrong API key, or the NZB key.
const KEY_REFUSAL_MARKERS: [&str; 2] = ["API Key Incorrect", "API Key Required"];
// SABnzbd's 403 body for a host name it does not serve.
const HOSTNAME_REFUSAL_MARKER: &str = "Hostname verification failed";
const KEY_REFUSED: &str = "SABnzbd rejected the API key. Copy the API key, not the NZB key, from Config → General in SABnzbd.";
const HOSTNAME_REFUSED: &str = "SABnzbd refused the address cider used. Connect by IP address, or add this host name to host_whitelist under Config → Special in SABnzbd.";
const NZB_REFUSED: &str =
    "SABnzbd refused the NZB: it is empty, it is not an NZB, or SABnzbd refuses duplicates";
const REQUEST_REFUSED: &str = "SABnzbd refused the request without a reason";
const REFUSED_WITH_REASON: &str = "SABnzbd refused the request:";
const NO_JOB_ID: &str = "SABnzbd accepted the NZB but named no job for it";
const FAILED_WITHOUT_REASON: &str = "SABnzbd marked the job failed without a reason";
// SABnzbd writes every message in its own UI language and ends each one about a
// post missing too many articles with this, untranslated. Anywhere else in a
// message the link may come from a file name the poster chose.
const DEAD_POST_ENDING: &str = " - https://sabnzbd.org/not-complete";
const NOT_ONE_JOB: &str = "the handle is not one SABnzbd job id";
const UNRECOGNISED_STATUS: &str = "unrecognised SABnzbd status";
const NOT_MEGABYTES: &str = "not a SABnzbd megabyte figure";
const NOT_TIMELEFT: &str = "not a SABnzbd time-left figure";
const LIST_TRUNCATED: &str =
    "SABnzbd listed only part of its jobs; cider does not see the jobs past the list limit";
const STILL_FINISHING: &str =
    "SABnzbd is still finishing this download; remove it again once it has finished.";

/// A configured SABnzbd download client.
#[derive(Debug)]
pub struct SabnzbdClient {
    id: DownloadClientId,
    name: String,
    http: Client,
    api_url: Url,
    api_key: SecretString,
    category_writes: CategoryWrites,
    path_mappings: PathMappings,
    unmapped: UnmappedNotice,
}

impl SabnzbdClient {
    /// A client for the SABnzbd at `base_url`, its HTTP client carrying
    /// `egress` as its connect-time egress guard. `api_key` is not empty.
    ///
    /// # Errors
    /// [`DownloadError::Other`] if the HTTP client's TLS backend fails to init.
    pub fn new(
        id: DownloadClientId,
        name: String,
        base_url: &BaseUrl,
        api_key: SecretString,
        category_writes: CategoryWrites,
        path_mappings: PathMappings,
        egress: EgressGuard,
    ) -> Result<Self, DownloadError> {
        debug_assert!(
            !api_key.expose().is_empty(),
            "precondition: the API key is not empty"
        );
        http_client::no_redirect(egress).map(|http| Self {
            id,
            name,
            http,
            api_url: base_url.endpoint(&[API_SEGMENT]),
            api_key,
            category_writes,
            path_mappings,
            unmapped: UnmappedNotice::default(),
        })
    }

    fn api_url(&self, params: &[(&str, &str)]) -> Url {
        let mut url = self.api_url.clone();
        url.query_pairs_mut()
            .extend_pairs(params)
            .append_pair(PARAM_OUTPUT, OUTPUT_JSON)
            .append_pair(PARAM_APIKEY, self.api_key.expose());
        url
    }

    async fn reply(&self, request: RequestBuilder) -> Result<Value, DownloadError> {
        let response = error::send_ok(request).await.map_err(map_http_error)?;
        error::read_body_capped(response)
            .await
            .map_err(map_http_error)
            .and_then(|body| serde_json::from_slice(&body).map_err(nzb::decode_error))
    }

    // A `{"status": false}` reply carrying SABnzbd's own `error` is a plain
    // rejection; one without is what `refusal` says it means.
    async fn call<T>(
        &self,
        request: RequestBuilder,
        refusal: BareRefusal,
    ) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        let reply = self.reply(request).await?;
        if reply.get(REPLY_STATUS) == Some(&Value::Bool(false)) {
            Err(self.refused(reply.get(REPLY_ERROR).and_then(Value::as_str), refusal))
        } else {
            serde_json::from_value(reply).map_err(nzb::decode_error)
        }
    }

    async fn get<T>(
        &self,
        params: &[(&str, &str)],
        refusal: BareRefusal,
    ) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        self.call(self.http.get(self.api_url(params)), refusal)
            .await
    }

    fn refused(&self, reason: Option<&str>, refusal: BareRefusal) -> DownloadError {
        reason.map_or_else(
            || refusal.error(),
            |reason| DownloadError::Rejected {
                reason: format!(
                    "{REFUSED_WITH_REASON} {}",
                    redact::log_excerpt(&reason.replace(self.api_key.expose(), SECRET_DISPLAY))
                ),
            },
        )
    }

    async fn ensure_category(&self) -> Result<(), DownloadError> {
        if self.category_writes == CategoryWrites::Never {
            return Ok(());
        }
        let listed: CategoriesReply = self
            .get(&[(PARAM_MODE, MODE_GET_CATEGORIES)], BareRefusal::Request)
            .await?;
        if listed
            .categories
            .iter()
            .any(|listed| listed == CIDER_CATEGORY)
        {
            Ok(())
        } else {
            self.get::<IgnoredAny>(
                &[
                    (PARAM_MODE, MODE_SET_CONFIG),
                    (PARAM_SECTION, SECTION_CATEGORIES),
                    (PARAM_NAME, CIDER_CATEGORY),
                    (PARAM_DIR, CIDER_CATEGORY),
                    (PARAM_POST_PROCESSING, POST_PROCESSING_UNPACK_AND_DELETE),
                ],
                BareRefusal::Request,
            )
            .await
            .map(drop)
        }
    }

    async fn add_file(&self, job: &JobName, nzb: Bytes) -> Result<String, DownloadError> {
        let params = [
            (PARAM_MODE, MODE_ADD_FILE),
            (PARAM_CATEGORY, CIDER_CATEGORY),
            (PARAM_JOB_NAME, job.as_str()),
        ];
        let upload =
            Part::stream(Body::from(nzb)).file_name(format!("{}{}", job.as_str(), nzb::EXTENSION));
        let request = self
            .http
            .post(self.api_url(&params))
            .multipart(Form::new().part(UPLOAD_FIELD, upload));
        let reply: AddReply = self.call(request, BareRefusal::Nzb).await?;
        reply
            .nzo_ids
            .into_iter()
            .next()
            .ok_or_else(|| DownloadError::Rejected {
                reason: NO_JOB_ID.to_owned(),
            })
    }

    async fn jobs(&self) -> Result<Vec<QueueItem>, DownloadError> {
        // The queue is read before the histories, so a job that finishes between
        // the reads is seen in both rather than in neither. It is read whole:
        // SABnzbd downloads one job at a time in queue order whatever its
        // category, so a job behind another category's job is waiting.
        let queue: QueueReply = self
            .get(
                &[(PARAM_MODE, MODE_QUEUE), (PARAM_LIMIT, SAB_LIST_LIMIT)],
                BareRefusal::Request,
            )
            .await?;
        self.warn_if_truncated(
            MODE_QUEUE,
            queue.queue.slots.len(),
            queue.queue.noofslots_total,
        );
        let finished: Vec<QueueItem> = self
            .history_rows()
            .await?
            .into_iter()
            .map(|row| self.history_item(row))
            .collect();
        let paused = queue.queue.paused;
        let mut slots = queue.queue.slots;
        slots.sort_by_key(|slot| slot.index);
        let waiting = slots
            .into_iter()
            .scan(false, |active_seen, slot| {
                let behind_active = *active_seen;
                *active_seen |= is_active(&slot.status);
                Some((slot, behind_active))
            })
            .filter(|(slot, _behind_active)| slot.cat == CIDER_CATEGORY)
            .map(|(slot, behind_active)| self.queue_item(slot, paused, behind_active));
        Ok(client::finished_first(finished, waiting))
    }

    fn warn_if_truncated(&self, list: &str, listed: usize, total: u64) {
        if u64::try_from(listed).is_ok_and(|listed| listed < total) {
            tracing::warn!(client = self.name, list, listed, total, "{LIST_TRUNCATED}");
        }
    }

    fn queue_item(&self, slot: QueueSlot, paused: bool, behind_active: bool) -> QueueItem {
        let downloaded_bytes = slot.mb.saturating_sub(slot.mbleft);
        QueueItem {
            handle: self.handle(slot.nzo_id),
            name: slot.filename,
            client: self.name.clone(),
            category: slot.cat,
            progress: client::transfer_progress(downloaded_bytes, slot.mb),
            state: map_queue_status(&slot.status, paused, behind_active),
            size_bytes: slot.mb,
            downloaded_bytes,
            speed_bytes_per_sec: 0,
            eta: slot.timeleft,
            save_path: PathBuf::new(),
            content_path: PathBuf::new(),
        }
    }

    fn history_item(&self, row: HistoryRow) -> QueueItem {
        let state = map_history_status(&row.status, &row.fail_message);
        let (downloaded_bytes, content_path) = match state {
            QueueState::Completed => (
                row.bytes,
                self.path_mappings
                    .translate(Path::new(&row.storage))
                    .into_owned(),
            ),
            QueueState::Errored { .. } | QueueState::DeadPost { .. } => (0, PathBuf::new()),
            _ => (row.bytes, PathBuf::new()),
        };
        QueueItem {
            handle: self.handle(row.nzo_id),
            name: row.name,
            client: self.name.clone(),
            category: row.category,
            progress: client::transfer_progress(downloaded_bytes, row.bytes),
            state,
            size_bytes: row.bytes,
            downloaded_bytes,
            speed_bytes_per_sec: 0,
            eta: None,
            save_path: PathBuf::new(),
            content_path,
        }
    }

    fn handle(&self, nzo_id: String) -> DownloadHandle {
        DownloadHandle {
            client_id: self.id,
            external_id: nzo_id,
        }
    }

    // Cider's category's history rows, as SABnzbd reports them.
    async fn history_rows(&self) -> Result<Vec<HistoryRow>, DownloadError> {
        let history: HistoryReply = self
            .get(
                &[
                    (PARAM_MODE, MODE_HISTORY),
                    (PARAM_CATEGORY, CIDER_CATEGORY),
                    (PARAM_LIMIT, SAB_LIST_LIMIT),
                ],
                BareRefusal::Request,
            )
            .await?;
        self.warn_if_truncated(
            MODE_HISTORY,
            history.history.slots.len(),
            history.history.noofslots,
        );
        Ok(history
            .history
            .slots
            .into_iter()
            .filter(|row| row.category == CIDER_CATEGORY)
            .collect())
    }

    // The complete directory as SABnzbd reports it, before the path mappings.
    async fn reported_complete_dir(&self) -> Result<PathBuf, DownloadError> {
        let reply: FullStatusReply = self
            .get(
                &[
                    (PARAM_MODE, MODE_FULL_STATUS),
                    (PARAM_SKIP_DASHBOARD, FLAG_ON),
                ],
                BareRefusal::Request,
            )
            .await?;
        Ok(PathBuf::from(reply.status.completedir))
    }

    async fn complete_dir(&self) -> Result<PathBuf, DownloadError> {
        Ok(self
            .path_mappings
            .translate(&self.reported_complete_dir().await?)
            .into_owned())
    }

    async fn queue_action(&self, action: &str, nzo_id: &str) -> Result<(), DownloadError> {
        self.get::<IgnoredAny>(
            &[
                (PARAM_MODE, MODE_QUEUE),
                (PARAM_NAME, action),
                (PARAM_VALUE, nzo_id),
            ],
            BareRefusal::Request,
        )
        .await
        .map(drop)
    }

    async fn delete_from_queue(
        &self,
        nzo_id: &str,
        delete_files: bool,
    ) -> Result<QueueRemoval, DownloadError> {
        let request = self
            .http
            .get(self.api_url(&delete_params(MODE_QUEUE, nzo_id, delete_files)));
        let reply: QueueDeleteReply =
            serde_json::from_value(self.reply(request).await?).map_err(nzb::decode_error)?;
        reply
            .removal(nzo_id)
            .ok_or_else(|| self.refused(reply.error.as_deref(), BareRefusal::Request))
    }

    async fn delete_from_history(
        &self,
        nzo_id: &str,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        self.get::<IgnoredAny>(
            &delete_params(MODE_HISTORY, nzo_id, delete_files),
            BareRefusal::Request,
        )
        .await
        .map(drop)
    }

    async fn confirm_removed(&self, nzo_id: &str) -> Result<(), DownloadError> {
        // SABnzbd answers a history delete of a job it is post-processing with
        // success, then finishes the job, so only its lists say whether the
        // job went.
        let queued: QueuedJobs = self
            .get(&job_list_params(MODE_QUEUE, nzo_id), BareRefusal::Request)
            .await?;
        let finished: FinishedJobs = self
            .get(&job_list_params(MODE_HISTORY, nzo_id), BareRefusal::Request)
            .await?;
        if queued.queue.lists(nzo_id) || finished.history.lists(nzo_id) {
            Err(DownloadError::Rejected {
                reason: STILL_FINISHING.to_owned(),
            })
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl DownloadClient for SabnzbdClient {
    fn id(&self) -> DownloadClientId {
        self.id
    }

    fn name(&self) -> &str {
        self.name.as_str()
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::new(DownloadClientKind::Sabnzbd, &self.api_url)
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        let upload = NzbUpload::of(request.release_url, &request.title, &request.files)?;
        self.ensure_category().await?;
        self.add_file(&upload.job, upload.nzb)
            .await
            .map(|nzo_id| self.handle(nzo_id))
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        client::stamped(self.jobs().await?, self.complete_dir()).await
    }

    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.queue_action(ACTION_PAUSE, nzo_id(handle)?).await
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.queue_action(ACTION_RESUME, nzo_id(handle)?).await
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        // The queue is asked first, so a job that finishes meanwhile is found in
        // the history; a history delete answers success whether or not it held
        // the job, so only the queue's reply says where the job was.
        let nzo_id = nzo_id(handle)?;
        match self.delete_from_queue(nzo_id, delete_files).await? {
            QueueRemoval::Removed => Ok(()),
            QueueRemoval::NotQueued => self.delete_from_history(nzo_id, delete_files).await,
        }?;
        self.confirm_removed(nzo_id).await
    }

    async fn finished_output(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        let nzo_id = nzo_id(handle)?;
        let rows = self.history_rows().await?;
        let completed =
            |row: &&HistoryRow| row.status == STATUS_COMPLETED && !row.storage.is_empty();
        match rows
            .iter()
            .filter(completed)
            .find(|row| row.nzo_id == nzo_id)
        {
            None => Ok(None),
            Some(job) => {
                let others: Vec<&Path> = rows
                    .iter()
                    .filter(completed)
                    .filter(|row| row.nzo_id != nzo_id)
                    .map(|row| Path::new(&row.storage))
                    .collect();
                let output = FinishedOutput::mapped(
                    &self.path_mappings,
                    &self.reported_complete_dir().await?,
                    Path::new(&job.storage),
                    &others,
                );
                Ok(self.unmapped.note(&self.name, output))
            }
        }
    }

    async fn health(&self) -> Result<(), DownloadError> {
        // The queue answers only to the API key, never to the NZB key, so this
        // read proves the key that every other call needs.
        self.get::<IgnoredAny>(
            &[(PARAM_MODE, MODE_QUEUE), (PARAM_LIMIT, HEALTH_LIST_LIMIT)],
            BareRefusal::Request,
        )
        .await?;
        // The key just read the queue, so a refusal here is of the call alone.
        self.ensure_category().await.map_err(|err| match err {
            DownloadError::AuthFailed { reason } => DownloadError::Rejected { reason },
            other => other,
        })
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        self.complete_dir().await
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

enum QueueRemoval {
    Removed,
    NotQueued,
}

#[derive(Deserialize)]
struct QueueDeleteReply {
    status: bool,
    #[serde(default)]
    nzo_ids: Vec<String>,
    error: Option<String>,
}

impl QueueDeleteReply {
    fn removal(&self, nzo_id: &str) -> Option<QueueRemoval> {
        // SABnzbd lists every job it removed, and answers a queue that held none
        // of the ids with `status: false` and no error.
        if self.error.is_some() {
            None
        } else if self.nzo_ids.iter().any(|removed| removed == nzo_id) {
            Some(QueueRemoval::Removed)
        } else if !self.status && self.nzo_ids.is_empty() {
            Some(QueueRemoval::NotQueued)
        } else {
            None
        }
    }
}

#[derive(Deserialize)]
struct AddReply {
    nzo_ids: Vec<String>,
}

#[derive(Deserialize)]
struct QueuedJobs {
    queue: JobIds,
}

#[derive(Deserialize)]
struct FinishedJobs {
    history: JobIds,
}

#[derive(Deserialize)]
struct JobIds {
    slots: Vec<JobId>,
}

impl JobIds {
    fn lists(&self, nzo_id: &str) -> bool {
        self.slots.iter().any(|slot| slot.nzo_id == nzo_id)
    }
}

#[derive(Deserialize)]
struct JobId {
    nzo_id: String,
}

#[derive(Deserialize)]
struct CategoriesReply {
    categories: Vec<String>,
}

#[derive(Deserialize)]
struct QueueReply {
    queue: QueueList,
}

#[derive(Deserialize)]
struct QueueList {
    paused: bool,
    noofslots_total: u64,
    slots: Vec<QueueSlot>,
}

#[derive(Deserialize)]
struct QueueSlot {
    index: u64,
    nzo_id: String,
    filename: String,
    cat: String,
    #[serde(deserialize_with = "deserialize_megabytes")]
    mb: u64,
    #[serde(deserialize_with = "deserialize_megabytes")]
    mbleft: u64,
    status: String,
    #[serde(deserialize_with = "deserialize_timeleft")]
    timeleft: Option<Duration>,
}

#[derive(Deserialize)]
struct HistoryReply {
    history: HistoryList,
}

#[derive(Deserialize)]
struct HistoryList {
    noofslots: u64,
    slots: Vec<HistoryRow>,
}

#[derive(Deserialize)]
struct HistoryRow {
    nzo_id: String,
    name: String,
    category: String,
    status: String,
    storage: String,
    bytes: u64,
    fail_message: String,
}

#[derive(Deserialize)]
struct FullStatusReply {
    status: ServerStatus,
}

#[derive(Deserialize)]
struct ServerStatus {
    completedir: String,
}

// What SABnzbd refusing a call without giving a reason means: a refused
// upload is SABnzbd's verdict on that NZB, any other bare refusal says nothing
// about a copy.
#[derive(Debug, Clone, Copy)]
enum BareRefusal {
    Request,
    Nzb,
}

impl BareRefusal {
    fn error(self) -> DownloadError {
        match self {
            Self::Request => DownloadError::Rejected {
                reason: REQUEST_REFUSED.to_owned(),
            },
            Self::Nzb => DownloadError::CopyRefused {
                reason: NZB_REFUSED.to_owned(),
                fault: CopyFault::Release,
            },
        }
    }
}

fn map_http_error(err: HttpError) -> DownloadError {
    let forbidden_body = match &err {
        HttpError::Upstream { status, body, .. } if *status == StatusCode::FORBIDDEN => {
            Some(body.as_str())
        }
        _ => None,
    };
    if forbidden_body.is_some_and(|body| body.contains(HOSTNAME_REFUSAL_MARKER)) {
        DownloadError::Rejected {
            reason: HOSTNAME_REFUSED.to_owned(),
        }
    } else if forbidden_body.is_some_and(|body| {
        KEY_REFUSAL_MARKERS
            .iter()
            .any(|marker| body.contains(marker))
    }) {
        DownloadError::AuthFailed {
            reason: KEY_REFUSED.to_owned(),
        }
    } else if err.status() == Some(StatusCode::NOT_FOUND) {
        // Every call goes to the one page every SABnzbd has.
        WrongService.into()
    } else {
        DownloadError::of_http(err)
    }
}

// One UUID as SABnzbd mints it, or `SABnzbd_nzo_` and letters and digits as an older SABnzbd minted it.
fn nzo_id(handle: &DownloadHandle) -> Result<&str, DownloadError> {
    let id = handle.external_id.as_str();
    let legacy = id.strip_prefix(LEGACY_NZO_PREFIX).is_some_and(|rest| {
        !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    let groups: Vec<&str> = id.split(UUID_SEPARATOR).collect();
    let uuid = groups.len() == UUID_GROUP_LENGTHS.len()
        && groups
            .iter()
            .zip(UUID_GROUP_LENGTHS)
            .all(|(group, length)| {
                group.len() == length
                    && group
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || UUID_HEX_LETTERS.contains(&byte))
            });
    if legacy || uuid {
        Ok(id)
    } else {
        Err(DownloadError::Rejected {
            reason: NOT_ONE_JOB.to_owned(),
        })
    }
}

fn delete_params<'params>(
    list: &'params str,
    nzo_id: &'params str,
    delete_files: bool,
) -> [(&'static str, &'params str); 4] {
    [
        (PARAM_MODE, list),
        (PARAM_NAME, ACTION_DELETE),
        (PARAM_VALUE, nzo_id),
        (
            PARAM_DELETE_FILES,
            if delete_files { FLAG_ON } else { FLAG_OFF },
        ),
    ]
}

fn job_list_params<'params>(
    list: &'params str,
    nzo_id: &'params str,
) -> [(&'static str, &'params str); 3] {
    [
        (PARAM_MODE, list),
        (PARAM_JOB_IDS, nzo_id),
        (PARAM_LIMIT, SAB_LIST_LIMIT),
    ]
}

fn is_active(status: &str) -> bool {
    matches!(status, STATUS_DOWNLOADING | STATUS_FETCHING)
}

fn map_queue_status(status: &str, paused: bool, behind_active: bool) -> QueueState {
    match status {
        STATUS_QUEUED | STATUS_PAUSED | STATUS_DOWNLOADING | STATUS_FETCHING | STATUS_CHECKING
        | STATUS_PROPAGATING | STATUS_GRABBING
            if paused =>
        {
            QueueState::Paused
        }
        STATUS_DOWNLOADING | STATUS_FETCHING if !behind_active => QueueState::Downloading,
        STATUS_PAUSED => QueueState::Paused,
        STATUS_QUEUED | STATUS_DOWNLOADING | STATUS_FETCHING | STATUS_CHECKING
        | STATUS_PROPAGATING | STATUS_GRABBING => QueueState::Queued,
        other => QueueState::Errored {
            reason: format!("{UNRECOGNISED_STATUS} `{}`", redact::log_excerpt(other)),
        },
    }
}

fn map_history_status(status: &str, fail_message: &str) -> QueueState {
    match status {
        STATUS_COMPLETED => QueueState::Completed,
        STATUS_FAILED if fail_message.is_empty() => QueueState::Errored {
            reason: FAILED_WITHOUT_REASON.to_owned(),
        },
        STATUS_FAILED if fail_message.ends_with(DEAD_POST_ENDING) => QueueState::DeadPost {
            reason: redact::log_excerpt(fail_message),
        },
        STATUS_FAILED => QueueState::Errored {
            reason: redact::log_excerpt(fail_message),
        },
        _ => QueueState::Relocating,
    }
}

fn megabytes_to_bytes(text: &str) -> Option<u64> {
    let (whole, fraction) = text.split_once(DECIMAL_POINT).unwrap_or((text, ""));
    let scale = DECIMAL_BASE.checked_pow(u32::try_from(fraction.len()).ok()?)?;
    let fraction = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().ok()?
    };
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(BYTES_PER_MEGABYTE)?
        .checked_add(fraction.checked_mul(BYTES_PER_MEGABYTE)? / scale)
}

fn timeleft_seconds(text: &str) -> Option<u64> {
    let fields: Vec<&str> = text.split(TIMELEFT_SEPARATOR).collect();
    (fields.len() <= TIMELEFT_FIELD_SECONDS.len())
        .then_some(fields)?
        .iter()
        .rev()
        .zip(TIMELEFT_FIELD_SECONDS)
        .try_fold(0_u64, |total, (field, seconds)| {
            field
                .parse::<u64>()
                .ok()?
                .checked_mul(seconds)?
                .checked_add(total)
        })
}

fn deserialize_megabytes<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer)
        .and_then(|text| megabytes_to_bytes(&text).ok_or_else(|| D::Error::custom(NOT_MEGABYTES)))
}

// SABnzbd writes `0:00:00` when it has no estimate.
fn deserialize_timeleft<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).and_then(|text| {
        timeleft_seconds(&text)
            .map(|seconds| (seconds != 0).then(|| Duration::from_secs(seconds)))
            .ok_or_else(|| D::Error::custom(NOT_TIMELEFT))
    })
}

#[cfg(test)]
mod test;
