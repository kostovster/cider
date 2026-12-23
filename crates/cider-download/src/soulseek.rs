//! The Soulseek download-client adapter, over slskd's REST transfers API.
//!
//! slskd models transfers **per file** with no batch rollup and no
//! stalled/vanished state. This adapter owns that gap: the queue item is
//! the **album batch** — an album folder's files, its disc folders' with them —
//! keyed by a deterministic `slsk://<peer>/<dir>` external id. The batch reads `Completed`
//! only when every file succeeded.
//!
//! slskd's transfer delete cancels a transfer and at most drops
//! its record — it never deletes a downloaded file — so
//! `remove(.., delete_files = true)` deletes the batch's completed files itself.
//!
//! ⚠️ **Unverified slskd wire shape.** That per-file transfers re-associate to
//! their album batch by **username + remote directory**, not slskd's batch id,
//! is pinned only by wiremock, not checked against a live slskd.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::path::sanitise_component;
use cider_common::redact;
use cider_common::slsk::{self, API_KEY_HEADER, SEPARATORS, SlskAddress, SlskdApplication};
use cider_core::{AudioFormat, DownloadClientKind};
use cider_http::egress::EgressGuard;
use cider_http::error::{self, HttpError};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{Error as TimeError, SignedDuration, Timestamp};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit};
use url::Url;

use crate::client::{
    self, Connection, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, NetworkSession, QueueItem, QueueState, ReleaseUrl,
    TransferFailures, TransferOutcome, WrongService,
};
use crate::confine::{self, Entry, path_excerpt};
use crate::endpoint::ClientEndpoint;
use crate::finished_output::FinishedOutput;
use crate::http_client;
use crate::path_mapping::PathMappings;

// slskd holds the listing open while it dials the peer and answers an offline one only after about 11s, past the shared 10s default, which would read a dead peer as a dead slskd.
const LISTING_TIMEOUT: Duration = Duration::from_secs(15);
// Bounds all of one grab's folder listings, whose count the peer's search answer sets; twice one listing's, so a two-disc copy gets each disc the time one folder had.
const GRAB_LISTINGS_TIMEOUT: Duration = LISTING_TIMEOUT.saturating_mul(2);
// slskd's error body is not echoed: it describes the peer, and no peer-derived text reaches a caller.
const PEER_SILENT: &str = "the soulseek peer did not answer the folder listing";
const NOT_A_BATCH_HANDLE: &str = "not a Soulseek batch handle";
const DOWNLOADS_SEGMENTS: [&str; 4] = ["api", "v0", "transfers", "downloads"];
const BATCHES_SEGMENTS: [&str; 5] = ["api", "v0", "transfers", "downloads", "batches"];
const EVENTS_SEGMENTS: [&str; 3] = ["api", "v0", "events"];
const APPLICATION_SEGMENTS: [&str; 3] = ["api", "v0", "application"];
const SERVER_SEGMENTS: [&str; 3] = ["api", "v0", "server"];
const USERS_SEGMENTS: [&str; 3] = ["api", "v0", "users"];
const DIRECTORY_SEGMENT: &str = "directory";
const QUERY_REMOVE: &str = "remove";
const QUERY_OFFSET: &str = "offset";
const QUERY_LIMIT: &str = "limit";
// A page of slskd's largest events stays far under the response-body cap.
const EVENTS_PAGE: usize = 1000;
const DOWNLOAD_FILE_COMPLETE: &str = "DownloadFileComplete";
const LOCAL_SEPARATOR: char = '/';
const DISC_FOLDER: &str = "Disc ";
const FOLDER_NOT_LISTED: &str = "the peer directory listing did not include the requested folder";
const FILE_NOT_LISTED: &str = "the peer folder no longer lists the file the grab names";
const DISC_TWICE: &str = "the peer folder holds two disc folders of one number";
const OVERFLOWING_SIZES: &str = "slskd reported file sizes that sum past what cider counts";
// slskd 0.26.2 words a file's enqueue failure in one of two forms: this one
// for a file it already holds a live transfer of (an album grabbed again finds
// it queued, not refused), and `Error: <exception text>` for one it could not
// enqueue. Any other wording is counted as another reason.
const ALREADY_QUEUED: &str = "Skipped: Already in progress";
const ENQUEUE_ERROR_PREFIX: &str = "Error: ";
const LOGGED_FAILURE_MESSAGES: usize = 3;
// A failed enqueue's reason uses cider's own words: slskd's text can repeat
// what a peer wrote.
const FAILED_TO_ENQUEUE: &str = "failed to enqueue";
const REFUSED_OTHERWISE: &str = "refused for another reason";
const CLIENT_ERROR: &str = "a client error";
const SERVER_ERROR: &str = "a server error";
const OTHER_STATUS: &str = "an unexpected status";
const LISTING_CALL: &str = "the folder listing";
const BATCH_CALL: &str = "the batch";
const DELETE_CALL: &str = "the transfer delete";
const DOWNLOADS_CALL: &str = "the transfer listing";
const EVENTS_CALL: &str = "the event listing";
const APPLICATION_CALL: &str = "the health check";
const RECONNECT_CALL: &str = "the reconnect";
const FILE: &str = "file";
const FILES: &str = "files";
// A full day reaches a peer that shares only in its own evening, in any time
// zone; the batches seen stuck in a peer's queue had waited for days.
const PEER_QUEUE_WAIT: SignedDuration = SignedDuration::from_hours(24);
// A peer whose transfer just timed out gets a while to come back before its
// file is asked for again.
const TIMED_OUT_RETRY_DELAY: SignedDuration = SignedDuration::from_mins(10);
// slskd writes a time it read back from its database as UTC with no offset.
const SLSKD_UTC_WITHOUT_OFFSET: &str = "%Y-%m-%dT%H:%M:%S%.f";
/// A peer directory as part of an album batch: a disc folder (`<album>\CD1`)
/// belongs to its parent album folder, any other directory is an album folder
/// of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumFolder<'dir> {
    album: &'dir str,
    disc: Option<u16>,
}

impl<'dir> AlbumFolder<'dir> {
    #[must_use]
    pub fn of(directory: &'dir str) -> Self {
        let directory = directory.trim_end_matches(SEPARATORS);
        directory
            .rsplit_once(SEPARATORS)
            .and_then(|(parent, name)| {
                let album = parent.trim_end_matches(SEPARATORS);
                (!album.is_empty())
                    .then_some(album)
                    .zip(cider_core::disc_folder_number(name))
            })
            .map_or(
                Self {
                    album: directory,
                    disc: None,
                },
                |(album, disc)| Self {
                    album,
                    disc: Some(disc),
                },
            )
    }

    /// The album folder's remote path, without trailing separators.
    #[must_use]
    pub const fn album(&self) -> &'dir str {
        self.album
    }

    /// The album folder's own name: its remote path's last component.
    #[must_use]
    pub fn name(&self) -> &'dir str {
        last_component(self.album)
    }

    /// The disc the directory holds, when it is a disc folder of its album.
    #[must_use]
    pub const fn disc(&self) -> Option<u16> {
        self.disc
    }

    /// Whether two distinct `directories` are disc folders of one album with
    /// one disc number.
    #[must_use]
    pub fn repeat_a_disc<I>(directories: I) -> bool
    where
        I: IntoIterator<Item = &'dir str>,
    {
        let discs: BTreeSet<(&str, u16, &str)> = directories
            .into_iter()
            .filter_map(|directory| {
                let folder = Self::of(directory);
                folder
                    .disc()
                    .map(|disc| (folder.album, disc, directory.trim_end_matches(SEPARATORS)))
            })
            .collect();
        let numbers: BTreeSet<(&str, u16)> = discs
            .iter()
            .map(|&(album, disc, _directory)| (album, disc))
            .collect();
        numbers.len() < discs.len()
    }

    // An album path already folded: its last component is never read as a disc.
    const fn whole(album: &'dir str) -> Self {
        Self { album, disc: None }
    }

    // Built only from a sanitised last component and cider's own disc folder
    // name, so slskd's path sanitising leaves it as is and no peer text reaches
    // a local path as a separator or traversal token.
    fn destination(&self) -> String {
        let album = sanitise_component(self.name());
        match self.disc {
            Some(disc) => format!("{album}{LOCAL_SEPARATOR}{DISC_FOLDER}{disc}"),
            None => album,
        }
    }
}

/// One file a peer path names: the folder before the path's last separator,
/// and the bare file name after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerFile<'path> {
    folder: &'path str,
    name: &'path str,
}

impl<'path> PeerFile<'path> {
    /// The peer folder holding the file.
    #[must_use]
    pub const fn folder(&self) -> &'path str {
        self.folder
    }

    /// The file's bare name in its folder.
    #[must_use]
    pub const fn name(&self) -> &'path str {
        self.name
    }

    /// The file `path` names, or `None` when it names no bare file in a folder.
    #[must_use]
    pub fn of(path: &'path str) -> Option<Self> {
        path.rsplit_once(SEPARATORS)
            .filter(|(folder, name)| {
                !folder.trim_end_matches(SEPARATORS).is_empty() && is_bare_name(name)
            })
            .map(|(folder, name)| Self { folder, name })
    }

    /// The file's path relative to the content path of the album batch its
    /// folder belongs to.
    #[must_use]
    pub fn content_file(&self) -> String {
        AlbumFolder::of(self.folder).disc.map_or_else(
            || self.name.to_owned(),
            |disc| format!("{DISC_FOLDER}{disc}{LOCAL_SEPARATOR}{}", self.name),
        )
    }
}

/// A configured Soulseek download client.
pub struct SoulseekClient {
    id: DownloadClientId,
    name: String,
    http: Client,
    base_url: BaseUrl,
    api_key: Option<String>,
    // Host downloads directory (container view, pre-translation), or `None` for a legacy row.
    downloads_dir: Option<PathBuf>,
    path_mappings: PathMappings,
    // One album batch is pushed at a time, belt-and-suspenders on top of slskd's own server-side serialisation.
    enqueue_gate: Semaphore,
    // Held per client so a test can shorten them.
    listing_timeout: Duration,
    grab_listings_timeout: Duration,
}

impl SoulseekClient {
    /// Construct a client from its resolved config, its HTTP client carrying
    /// `egress` as its connect-time egress guard.
    ///
    /// # Errors
    /// [`DownloadError::Other`] if the HTTP client's TLS backend fails to init.
    pub fn create(
        id: DownloadClientId,
        name: String,
        base_url: BaseUrl,
        api_key: Option<String>,
        downloads_dir: Option<PathBuf>,
        path_mappings: PathMappings,
        egress: EgressGuard,
    ) -> Result<Self, DownloadError> {
        // The key rides X-API-Key; slskd's JSON API never legitimately redirects,
        // so refusing redirects stops a hostile upstream replaying the key.
        http_client::no_redirect(egress).map(|http| Self {
            id,
            name,
            http,
            base_url,
            api_key,
            downloads_dir,
            path_mappings,
            enqueue_gate: Semaphore::new(1),
            listing_timeout: LISTING_TIMEOUT,
            grab_listings_timeout: GRAB_LISTINGS_TIMEOUT,
        })
    }

    async fn application(&self) -> Result<SlskdApplication, DownloadError> {
        let url = self.base_url.endpoint(&APPLICATION_SEGMENTS);
        SlskdCall::Application
            .answer(self.request(Method::GET, url))
            .await
    }

    fn host_downloads_dir(&self) -> Option<PathBuf> {
        self.downloads_dir
            .as_ref()
            .map(|dir| self.path_mappings.translate(dir).into_owned())
    }

    // A vanished or unreadable mount is surfaced as a probe failure so `/test` catches a mis-set path before an import silently fails on it.
    async fn check_downloads_dir_readable(&self) -> Result<(), DownloadError> {
        let Some(dir) = self.host_downloads_dir() else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || {
            std::fs::read_dir(&dir).map(drop).map_err(|err| (dir, err))
        })
        .await
        .map_err(|err| DownloadError::Other {
            source: Box::new(err),
        })?
        .map_err(|(path, source)| {
            tracing::debug!(
                folder = %path.display(),
                error = %source,
                "cider cannot list slskd's downloads folder"
            );
            DownloadError::FolderUnread { path, source }
        })
    }

    // `queue()` reports this folder as `content_path` and `remove()` deletes
    // from it, so the import and the cleanup never disagree on it.
    fn reconstruct_content_path(&self, folder: AlbumFolder<'_>) -> Option<PathBuf> {
        self.downloads_dir.as_ref().map(|dir| {
            self.path_mappings
                .translate(&dir.join(folder.destination()))
                .into_owned()
        })
    }

    fn batch_queue_item(
        &self,
        peer: &str,
        album: &AlbumDownloads,
        now: Timestamp,
    ) -> Option<QueueItem> {
        let remote_folder = last_component(&album.album).to_owned();
        let Some(content_path) = self.reconstruct_content_path(AlbumFolder::whole(&album.album))
        else {
            tracing::warn!(
                client = self.name,
                peer = %redact::log_excerpt(peer),
                folder = %redact::log_excerpt(&remote_folder),
                "Soulseek client has no configured downloads directory; cannot reconstruct the content path, omitting the completed folder from the queue view"
            );
            return None;
        };
        // The sizes are what the peer reported, so a crafted folder can sum past
        // u64::MAX; no real folder does, so the batch is the release's failure.
        let sum = |bytes: fn(&SlskdFile) -> u64| {
            album
                .files
                .iter()
                .try_fold(0_u64, |total, file| total.checked_add(bytes(file)))
        };
        let (state, size_bytes, downloaded_bytes) = sum(|file| file.size)
            .zip(sum(|file| file.bytes_transferred))
            .map_or_else(
                || {
                    tracing::warn!(
                        client = self.name,
                        peer = %redact::log_excerpt(peer),
                        folder = %redact::log_excerpt(&remote_folder),
                        "slskd reported file sizes for a Soulseek batch that sum past what cider counts; reporting the batch as errored"
                    );
                    (
                        QueueState::Errored {
                            reason: OVERFLOWING_SIZES.to_owned(),
                        },
                        0,
                        0,
                    )
                },
                |(size_bytes, downloaded_bytes)| {
                    (
                        aggregate_state(&album.files, now),
                        size_bytes,
                        downloaded_bytes,
                    )
                },
            );
        // slskd reports averageSpeed as a computed float; sum and round to the u64
        // QueueItem field. Non-negative and far below 2^53, so the round-then-cast
        // is exact within u64.
        let speed_sum = album
            .files
            .iter()
            .map(|file| file.average_speed)
            .sum::<f64>();
        // allow-reason: speed_sum is a finite non-negative byte/sec rate well under 2^53; rounding then narrowing to the u64 speed field is exact and cannot wrap.
        #[allow(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let speed_bytes_per_sec = speed_sum.round() as u64;
        let progress = client::transfer_progress(downloaded_bytes, size_bytes);
        Some(QueueItem {
            handle: DownloadHandle {
                client_id: self.id,
                // The handle `enqueue` returned, so a grab's stored handle re-associates with its live transfers.
                external_id: SlskAddress::folder(peer.to_owned(), &album.album).client_handle(),
            },
            name: remote_folder,
            client: self.name.clone(),
            category: String::new(),
            progress,
            state,
            size_bytes,
            downloaded_bytes,
            speed_bytes_per_sec,
            eta: None,
            save_path: self.host_downloads_dir().unwrap_or_default(),
            content_path,
        })
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let mut request = self.http.request(method, url);
        if let Some(key) = self.api_key.as_deref() {
            request = request.header(API_KEY_HEADER, key);
        }
        request
    }

    async fn enqueue_turn(&self) -> Result<SemaphorePermit<'_>, DownloadError> {
        self.enqueue_gate
            .acquire()
            .await
            .map_err(|err| DownloadError::Other {
                source: Box::new(err),
            })
    }

    async fn list_directory(
        &self,
        peer: &str,
        remote_dir: &str,
    ) -> Result<Vec<SlskdDirectoryListing>, DownloadError> {
        let segments: Vec<&str> = USERS_SEGMENTS
            .into_iter()
            .chain([peer, DIRECTORY_SEGMENT])
            .collect();
        let url = self.base_url.endpoint(&segments);
        let request = self
            .request(Method::POST, url)
            .timeout(self.listing_timeout)
            .json(&DirectoryRequest {
                directory: remote_dir,
            });
        let response = error::send(request).await.map_err(map_listing_send_error)?;
        let response = if response.status().is_success() {
            Ok(response)
        } else {
            Err(SlskdCall::Listing.status_error(error::map_response(response).await))
        }?;
        let body = error::read_body_capped(response)
            .await
            .map_err(DownloadError::of_http)?;
        // slskd answers with an array of folder entries; which folders it holds
        // is the peer's program's choice.
        SlskdCall::Listing.decode(&body)
    }

    // A peer running slskd answers a folder with every file beneath it as bare
    // names in one entry, so only a folder listed by itself names where its
    // files lie.
    async fn list_folders<'folders, I>(
        &self,
        peer: &str,
        folders: I,
    ) -> Result<Vec<SlskdDirectoryListing>, DownloadError>
    where
        I: IntoIterator<Item = &'folders str>,
    {
        let listed = async move {
            let mut listings = Vec::new();
            for folder in folders {
                let own = self
                    .list_directory(peer, folder)
                    .await?
                    .into_iter()
                    .find(|listing| dir_names_match(folder, &listing.name))
                    .ok_or_else(|| DownloadError::CopyRefused {
                        reason: FOLDER_NOT_LISTED.to_owned(),
                        fault: CopyFault::Peer,
                    })?;
                listings.push(own);
            }
            Ok(listings)
        };
        tokio::time::timeout(self.grab_listings_timeout, listed)
            .await
            .unwrap_or_else(|_elapsed| {
                tracing::debug!("slskd's folder listings for one grab outlasted their bound");
                Err(DownloadError::CopyRefused {
                    reason: PEER_SILENT.to_owned(),
                    fault: CopyFault::Peer,
                })
            })
    }

    // Never sends a batch id: slskd keeps every batch record and refuses a
    // reused id for good.
    async fn enqueue_batch(
        &self,
        peer: &str,
        batch: &FolderBatch,
        files: usize,
    ) -> Result<BatchEnqueued, DownloadError> {
        let url = self.base_url.endpoint(&BATCHES_SEGMENTS);
        let request = self.request(Method::POST, url).json(&BatchRequest {
            username: peer,
            files: &batch.files,
            options: BatchOptions {
                destination: &batch.destination,
            },
        });
        SlskdCall::Batch { files }.answer(request).await
    }

    // The album is queued whole or not at all: when a batch fails, or slskd
    // refuses one of its files for any reason but already holding it, every
    // transfer this call queued is dropped.
    async fn enqueue_album(
        &self,
        peer: &str,
        batches: &[FolderBatch],
    ) -> Result<(), DownloadError> {
        let files: usize = batches.iter().map(|batch| batch.files.len()).sum();
        let mut queued: Vec<String> = Vec::new();
        let mut outcome = Ok(());
        for batch in batches {
            outcome = self
                .enqueue_batch(peer, batch, files)
                .await
                .and_then(|enqueued| {
                    queued.extend(enqueued.transfer_ids());
                    enqueued.refusal(files)
                });
            if outcome.is_err() {
                break;
            }
        }
        if outcome.is_err() {
            self.drop_queued(peer, &queued).await;
        }
        outcome
    }

    // Best effort: a transfer left behind downloads into the album's folder and
    // is seen by nothing, so each failure is logged.
    async fn drop_queued(&self, peer: &str, ids: &[String]) {
        if let Err(reason) = self
            .delete_transfers(peer, ids.iter().map(String::as_str), Records::Drop)
            .await
        {
            tracing::warn!(
                client = self.name,
                reason = %reason,
                "a Soulseek album enqueue failed part way and could not drop every transfer it had queued"
            );
        }
    }

    async fn fetch_downloads(&self) -> Result<Vec<SlskdUserDownloads>, DownloadError> {
        let url = self.base_url.endpoint(&DOWNLOADS_SEGMENTS);
        SlskdCall::Downloads
            .answer(self.request(Method::GET, url))
            .await
    }

    async fn delete_transfers<'ids, I>(
        &self,
        peer: &str,
        ids: I,
        records: Records,
    ) -> Result<(), String>
    where
        I: IntoIterator<Item = &'ids str>,
    {
        let mut outcomes = Vec::new();
        for id in ids {
            outcomes.push(
                self.delete_transfer(peer, id, records)
                    .await
                    .map_err(|err| err.to_string()),
            );
        }
        let what = match records {
            Records::Keep => "Soulseek transfer cancel(s)",
            Records::Drop => "Soulseek transfer delete(s)",
        };
        summarise_deletes(what, outcomes)
    }

    // slskd deletes no file here, whatever the flag; the bytes are `Self::delete_batch_files`'s.
    async fn delete_transfer(
        &self,
        peer: &str,
        id: &str,
        records: Records,
    ) -> Result<(), DownloadError> {
        let segments: Vec<&str> = DOWNLOADS_SEGMENTS.into_iter().chain([peer, id]).collect();
        let mut url = self.base_url.endpoint(&segments);
        url.query_pairs_mut()
            .append_pair(QUERY_REMOVE, &matches!(records, Records::Drop).to_string());
        error::send_ok(self.request(Method::DELETE, url))
            .await
            .map(drop)
            .map_err(|err| SlskdCall::TransferDelete.status_error(err))
    }

    async fn delete_batch_files(
        &self,
        batch: &BatchId,
        directories: &[&SlskdDirectoryDownloads],
    ) -> Result<(), DiskFailure> {
        if directories.is_empty() {
            if let Some(folder) =
                self.reconstruct_content_path(AlbumFolder::whole(&batch.remote_dir))
            {
                tracing::warn!(
                    client = self.name,
                    folder = %path_excerpt(&folder),
                    "the removed Soulseek batch has no transfer records left to list its files; left its folder on disk"
                );
            } else {
                tracing::warn!(
                    client = self.name,
                    "the removed Soulseek batch has no transfer records left to list its files, and the client has no downloads directory; left any folder it had on disk"
                );
            }
            return Ok(());
        }
        let Some(root) = self.host_downloads_dir() else {
            return Err(DiskFailure::NoDownloadsDir);
        };
        let completions = self
            .batch_completions(directories)
            .await
            .map_err(DiskFailure::Events)?;
        let folders = self.written_folders(directories, &completions);
        let report =
            tokio::task::spawn_blocking(move || delete_batch_files_blocking(&root, &folders))
                .await
                .map_err(|err| DiskFailure::Task(err.to_string()))?;
        for outcome in &report.files {
            if let FileOutcome::Left { path, reason } = outcome {
                self.log_left_file(path, reason);
            }
        }
        report.into_result()
    }

    async fn batch_completions(
        &self,
        directories: &[&SlskdDirectoryDownloads],
    ) -> Result<Completions, DownloadError> {
        let succeeded: Vec<&SlskdFile> = directories
            .iter()
            .flat_map(|directory| &directory.files)
            .filter(|file| file.succeeded())
            .collect();
        if succeeded.is_empty() {
            Ok(Completions::default())
        } else {
            self.fetch_completions(earliest_end(&succeeded)).await
        }
    }

    // slskd lists its events newest first and stamps a completion with its
    // transfer's end, so a page past the batch's earliest end holds neither a
    // completion of the batch nor a later one naming the same path.
    async fn fetch_completions(
        &self,
        earliest_end: Option<Timestamp>,
    ) -> Result<Completions, DownloadError> {
        let mut newest_first = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.fetch_events(offset).await?;
            let last_page = page.len() < EVENTS_PAGE
                || earliest_end.is_some_and(|end| {
                    page.last()
                        .and_then(SlskdEvent::time)
                        .is_some_and(|oldest| oldest < end)
                });
            newest_first.extend(
                page.iter()
                    .filter(|event| event.kind == DOWNLOAD_FILE_COMPLETE)
                    .map(SlskdEvent::completion)
                    .collect::<Result<Vec<_>, _>>()?,
            );
            if last_page {
                break Ok(Completions { newest_first });
            }
            offset += EVENTS_PAGE;
        }
    }

    async fn fetch_events(&self, offset: usize) -> Result<Vec<SlskdEvent>, DownloadError> {
        let mut url = self.base_url.endpoint(&EVENTS_SEGMENTS);
        url.query_pairs_mut()
            .append_pair(QUERY_OFFSET, &offset.to_string())
            .append_pair(QUERY_LIMIT, &EVENTS_PAGE.to_string());
        SlskdCall::Events
            .answer(self.request(Method::GET, url))
            .await
    }

    fn written_folders(
        &self,
        directories: &[&SlskdDirectoryDownloads],
        completions: &Completions,
    ) -> Vec<BatchFolder> {
        let batch_ids: Vec<&str> = directories
            .iter()
            .flat_map(|directory| &directory.files)
            .filter(|file| file.succeeded())
            .map(|file| file.id.as_str())
            .collect();
        directories
            .iter()
            .filter_map(|directory| {
                let album_folder = AlbumFolder::of(&directory.directory);
                self.reconstruct_content_path(album_folder).map(|folder| {
                    let destination = album_folder.destination();
                    let files = directory
                        .files
                        .iter()
                        .filter(|file| file.succeeded())
                        .filter_map(|file| {
                            self.written_file(completions, &batch_ids, &folder, &destination, file)
                        })
                        .collect();
                    BatchFolder { folder, files }
                })
            })
            .collect()
    }

    fn written_file(
        &self,
        completions: &Completions,
        batch_ids: &[&str],
        folder: &Path,
        destination: &str,
        file: &SlskdFile,
    ) -> Option<BatchFile> {
        match completions.written_by(&file.id, destination, batch_ids) {
            Written::File(name) => Some(BatchFile {
                name: name.to_owned(),
                size: file.size,
            }),
            Written::Unnamed => {
                tracing::warn!(
                    client = self.name,
                    folder = %path_excerpt(folder),
                    record = %redact::log_excerpt(&file.filename),
                    "left the file of a removed Soulseek batch's transfer record on disk: slskd's events name no file its transfer completed in the batch's folder, so the file it wrote cannot be named"
                );
                None
            }
            Written::Rewritten(name) => {
                self.log_left_file(&folder.join(name), &LeftReason::Rewritten);
                None
            }
            Written::ByAnotherRecord => None,
        }
    }

    fn log_left_file(&self, path: &Path, reason: &LeftReason) {
        match reason {
            LeftReason::Rewritten => tracing::warn!(
                client = self.name,
                path = %path_excerpt(path),
                "left a file of a removed Soulseek batch: another transfer completed the same path after it, so the file there is that transfer's download"
            ),
            LeftReason::SizeMismatch {
                on_disk_bytes,
                record_bytes,
            } => tracing::warn!(
                client = self.name,
                path = %path_excerpt(path),
                on_disk_bytes,
                record_bytes,
                "left a file under a removed Soulseek batch's name: its size differs from the batch's transfer record, so it cannot be proven this batch's download"
            ),
        }
    }
}

#[async_trait]
impl DownloadClient for SoulseekClient {
    fn id(&self) -> DownloadClientId {
        self.id
    }

    fn name(&self) -> &str {
        self.name.as_str()
    }

    fn endpoint(&self) -> ClientEndpoint {
        ClientEndpoint::new(DownloadClientKind::Soulseek, self.base_url.as_url())
    }

    async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        let ReleaseUrl::PeerFolder { peer, remote_dir } = &request.release_url else {
            return Err(DownloadError::Rejected {
                reason: "the Soulseek client only accepts a peer-folder (slsk://) release"
                    .to_owned(),
            });
        };
        // Fail closed: a peer folder is only safe to batch-grab
        // against the audio-file count the matcher recorded when it verified the
        // folder. Without that expectation there is nothing to check the live
        // listing against, so refuse rather than grab a folder that may have been
        // re-shared since the match.
        let Some(matched) = &request.soulseek_match else {
            return Err(DownloadError::Rejected {
                reason: "soulseek enqueue without a match-time audio-file count expectation"
                    .to_owned(),
            });
        };
        let _permit = self.enqueue_turn().await?;
        let listings = self.list_folders(peer, matched.folders()).await?;
        let (batches, album_dir) = match &request.files {
            FileSelection::Whole => (
                FolderBatch::of_album(remote_dir, &listings)?,
                remote_dir.as_str(),
            ),
            FileSelection::Only(names) => (
                vec![FolderBatch::of_files(
                    remote_dir,
                    names.as_slice(),
                    &listings,
                )?],
                AlbumFolder::of(remote_dir).album(),
            ),
        };
        let file_count: usize = batches.iter().map(|batch| batch.files.len()).sum();
        if file_count == 0 {
            return Err(DownloadError::CopyRefused {
                // remote_dir is peer-authored; kept out of the message so no
                // attacker-controlled text reaches a log/UI here.
                reason: "the peer folder holds no audio files to enqueue".to_owned(),
                fault: CopyFault::Peer,
            });
        }
        // Fail closed on a drifted share: peers edit their
        // folders, so if the live audio-file count no longer matches what the
        // matcher counted, the batch is not the album that was verified — fail the
        // grab rather than import a partial or wrong-edition folder. The refusal
        // is the copy's: the automatic loops blocklist a copy refused twice.
        let audio_count = u32::try_from(file_count).unwrap_or(u32::MAX);
        let expected_audio_count = matched.audio_files();
        if audio_count != expected_audio_count {
            // Keep both counts out of the returned reason: echoing the live count
            // (and the expectation) back to an authenticated caller turns the gate
            // into a two-request oracle for the value that satisfies it. The
            // numbers go to the operator's debug log instead.
            tracing::debug!(
                audio_count,
                expected_audio_count,
                "soulseek peer folder audio-file count drifted from the match-time expectation"
            );
            return Err(DownloadError::CopyRefused {
                reason: "the soulseek peer folder drifted since it was matched".to_owned(),
                fault: CopyFault::Peer,
            });
        }
        self.enqueue_album(peer, &batches).await?;
        // Each half is encoded so a `/` in the peer cannot masquerade as the
        // peer/dir separator: peer `a/b`+dir `c` and peer `a`+dir `b/c` must NOT
        // collide, or remove() could purge a DIFFERENT batch. Trailing separators
        // are trimmed so a slskd string carrying one here but not in the listing
        // still yields the same handle; slash-DIRECTION asymmetry (`/` vs `\`
        // mid-path) cannot be normalised blind without risking a corrupted name.
        Ok(DownloadHandle {
            client_id: self.id,
            external_id: SlskAddress::folder(peer.to_owned(), album_dir).client_handle(),
        })
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        let users = self.fetch_downloads().await?;
        let now = Timestamp::now();
        Ok(users
            .into_iter()
            .flat_map(|user| {
                AlbumDownloads::group(user.directories)
                    .into_iter()
                    .map(move |album| (user.username.clone(), album))
            })
            .filter_map(|(peer, album)| self.batch_queue_item(&peer, &album, now))
            .collect())
    }

    async fn pause(&self, _handle: &DownloadHandle) -> Result<(), DownloadError> {
        // slskd downloads are peer-driven and cannot be meaningfully paused;
        // treated as a no-op so the control surface stays uniform.
        Ok(())
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        let batch = BatchId::of(handle)?;
        let users = self.fetch_downloads().await?;
        let retries: Vec<FolderBatch> = batch
            .directories(&users)
            .into_iter()
            .map(|directory| FolderBatch {
                destination: AlbumFolder::of(&directory.directory).destination(),
                files: directory
                    .files
                    .iter()
                    .filter(|file| {
                        map_file_state(&file.state) == FileState::Ended(TransferOutcome::TimedOut)
                    })
                    .map(|file| EnqueueFile {
                        filename: file.filename.clone(),
                        size: file.size,
                    })
                    .collect(),
            })
            .filter(|retry| !retry.files.is_empty())
            .collect();
        if retries.is_empty() {
            Ok(())
        } else {
            let _permit = self.enqueue_turn().await?;
            self.enqueue_album(&batch.peer, &retries).await
        }
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        let batch = BatchId::of(handle)?;
        // slskd deletes transfers by per-file id, and its delete cancels a
        // transfer and, with `remove=true`, drops its RECORD — slskd never deletes
        // a downloaded file. The records are also cider's only list of the batch's
        // files, so the files go first and the records only once that disk work is
        // done: a batch whose disk work failed keeps its records, so a retry can
        // still find what is left. The transfers are cancelled before the disk
        // work either way, so one kept for a retry never keeps downloading. Every
        // delete of each kind is attempted before failing, so one dead delete
        // never leaks the rest of the batch.
        let users = self.fetch_downloads().await?;
        let directories = batch.directories(&users);
        if !delete_files {
            return self
                .delete_transfers(&batch.peer, transfer_ids(&directories), Records::Drop)
                .await
                .map_err(|reason| DownloadError::Rejected { reason });
        }
        let cancels = self
            .delete_transfers(&batch.peer, transfer_ids(&directories), Records::Keep)
            .await;
        match self.delete_batch_files(&batch, &directories).await {
            // The record drop cancels again, so an earlier failed cancel is moot.
            Ok(()) => {
                self.delete_transfers(&batch.peer, transfer_ids(&directories), Records::Drop)
                    .await
            }
            Err(failure) => Err([
                Some(failure.describe()),
                cancels.err(),
                Some(failure.records_kept().to_owned()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("; ")),
        }
        .map_err(|reason| DownloadError::Rejected { reason })
    }

    // The removal itself deletes a batch's files.
    async fn finished_output(
        &self,
        _handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        Ok(None)
    }

    async fn health(&self) -> Result<(), DownloadError> {
        // A mis-set downloads directory is as fatal to an import as an
        // unreachable slskd, so `/test` checks it before the network probe.
        self.check_downloads_dir_readable().await?;
        self.application()
            .await?
            .offline_reason()
            .map_or(Ok(()), |reason| Err(DownloadError::Offline { reason }))
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        // The host downloads directory the batch lands in. Empty only for a
        // legacy row with no configured directory; a Soulseek client requires
        // one at the REST layer.
        Ok(self.host_downloads_dir().unwrap_or_default())
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        Some(self)
    }
}

#[async_trait]
impl NetworkSession for SoulseekClient {
    // No downloads-directory check: a broken directory must not hide a hang.
    async fn connection(&self) -> Result<Connection, DownloadError> {
        self.application()
            .await
            .map(|application| connection_of(&application))
    }

    // slskd's action takes no parameter, so no body and no content type go.
    async fn reconnect(&self) -> Result<(), DownloadError> {
        let url = self.base_url.endpoint(&SERVER_SEGMENTS);
        error::send_ok(self.request(Method::PUT, url))
            .await
            .map(drop)
            .map_err(|err| SlskdCall::Reconnect.status_error(err))
    }
}

fn connection_of(application: &SlskdApplication) -> Connection {
    if application.is_logged_in() {
        Connection::LoggedIn
    } else if application.is_disconnecting() {
        Connection::Disconnecting
    } else {
        Connection::NotLoggedIn
    }
}

// slskd's answer to a failed call, and serde's message on one that does not
// decode, can repeat what a peer wrote (an offline peer's 404 names it), so
// they reach only the DEBUG log and the error carries the call, the status and
// cider's own words.
#[derive(Debug, Clone, Copy)]
enum SlskdCall {
    Listing,
    Batch { files: usize },
    TransferDelete,
    Downloads,
    Events,
    Application,
    Reconnect,
}

impl SlskdCall {
    async fn answer<T>(self, request: RequestBuilder) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        let response = error::send_ok(request)
            .await
            .map_err(|err| self.status_error(err))?;
        let body = error::read_body_capped(response)
            .await
            .map_err(DownloadError::of_http)?;
        self.decode(&body)
    }

    fn status_error(self, err: HttpError) -> DownloadError {
        match err {
            HttpError::Upstream { status, body, .. } => {
                tracing::debug!(
                    call = ?self,
                    %status,
                    answer = %redact::log_excerpt(&body),
                    "slskd did not take a Soulseek call"
                );
                self.status_failure(status)
            }
            other => DownloadError::of_http(other),
        }
    }

    fn status_failure(self, status: StatusCode) -> DownloadError {
        let reason = || {
            self.reason(&format!(
                "slskd answered {} with {} ({status})",
                self.noun(),
                status_class(status)
            ))
        };
        match status {
            // slskd answers a listing of a peer it could not reach with a 5xx,
            // so that is the peer's failure, not slskd's.
            _ if matches!(self, Self::Listing) && status.is_server_error() => {
                DownloadError::CopyRefused {
                    reason: PEER_SILENT.to_owned(),
                    fault: CopyFault::Peer,
                }
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                DownloadError::AuthFailed { reason: reason() }
            }
            // Every slskd has the health check's page.
            StatusCode::NOT_FOUND if matches!(self, Self::Application) => WrongService.into(),
            _ if status.is_client_error() => DownloadError::Rejected { reason: reason() },
            // The body field carries cider's words, never slskd's answer.
            _ => DownloadError::Unreachable {
                source: HttpError::Upstream {
                    status,
                    body: reason(),
                    retry_after: None,
                    challenged: false,
                },
            },
        }
    }

    fn decode<T>(self, body: &[u8]) -> Result<T, DownloadError>
    where
        T: DeserializeOwned,
    {
        serde_json::from_slice(body).map_err(|err| {
            tracing::debug!(
                call = ?self,
                error = %redact::log_excerpt(&err.to_string()),
                "slskd's answer to a Soulseek call did not decode"
            );
            DownloadError::Other {
                source: self.undecodable(err.line(), err.column()).into(),
            }
        })
    }

    const fn noun(self) -> &'static str {
        match self {
            Self::Listing => LISTING_CALL,
            Self::Batch { .. } => BATCH_CALL,
            Self::TransferDelete => DELETE_CALL,
            Self::Downloads => DOWNLOADS_CALL,
            Self::Events => EVENTS_CALL,
            Self::Application => APPLICATION_CALL,
            Self::Reconnect => RECONNECT_CALL,
        }
    }

    fn undecodable(self, line: usize, column: usize) -> String {
        match self {
            // slskd took the batch, and its transfers stay queued: their ids
            // are in the answer that did not decode.
            Self::Batch { .. } => format!(
                "slskd took {BATCH_CALL} but its answer did not decode (line {line}, column {column})"
            ),
            Self::Listing
            | Self::TransferDelete
            | Self::Downloads
            | Self::Events
            | Self::Application
            | Self::Reconnect => format!(
                "slskd's answer to {} did not decode (line {line}, column {column})",
                self.noun()
            ),
        }
    }

    fn reason(self, failure: &str) -> String {
        match self {
            Self::Batch { files } => format!("none of {} queued: {failure}", counted_files(files)),
            Self::Listing
            | Self::TransferDelete
            | Self::Downloads
            | Self::Events
            | Self::Application
            | Self::Reconnect => failure.to_owned(),
        }
    }
}

#[derive(Clone, Copy)]
enum Records {
    Keep,
    Drop,
}

struct BatchId {
    peer: String,
    remote_dir: String,
}

impl BatchId {
    fn of(handle: &DownloadHandle) -> Result<Self, DownloadError> {
        SlskAddress::parse(&handle.external_id)
            .map(|SlskAddress { peer, path }| Self {
                peer,
                remote_dir: path,
            })
            .ok_or_else(|| DownloadError::Rejected {
                reason: NOT_A_BATCH_HANDLE.to_owned(),
            })
    }

    fn owns(&self, user: &SlskdUserDownloads, directory: &SlskdDirectoryDownloads) -> bool {
        user.username == self.peer
            && AlbumFolder::of(&directory.directory).album() == self.remote_dir
    }

    fn directories<'users>(
        &self,
        users: &'users [SlskdUserDownloads],
    ) -> Vec<&'users SlskdDirectoryDownloads> {
        users
            .iter()
            .flat_map(|user| {
                user.directories
                    .iter()
                    .filter(move |directory| self.owns(user, directory))
            })
            .collect()
    }
}

struct FolderBatch {
    destination: String,
    files: Vec<EnqueueFile>,
}

impl FolderBatch {
    fn of_album(
        remote_dir: &str,
        listings: &[SlskdDirectoryListing],
    ) -> Result<Vec<Self>, DownloadError> {
        let mut folders: Vec<(AlbumFolder<'_>, &SlskdDirectoryListing)> = listings
            .iter()
            .map(|listing| (AlbumFolder::of(&listing.name), listing))
            .filter(|(folder, _listing)| dir_names_match(remote_dir, folder.album()))
            .collect();
        folders.sort_by_key(|(folder, _listing)| folder.disc());
        if folders.is_empty() {
            Err(DownloadError::CopyRefused {
                reason: FOLDER_NOT_LISTED.to_owned(),
                fault: CopyFault::Peer,
            })
        } else if AlbumFolder::repeat_a_disc(
            folders
                .iter()
                .map(|(_folder, listing)| listing.name.as_str()),
        ) {
            Err(DownloadError::CopyRefused {
                reason: DISC_TWICE.to_owned(),
                fault: CopyFault::Peer,
            })
        } else {
            folders
                .into_iter()
                .map(|(folder, listing)| Self::of_folder(folder, listing))
                .filter(|batch| !matches!(batch, Ok(batch) if batch.files.is_empty()))
                .collect()
        }
    }

    fn of_files(
        remote_dir: &str,
        names: &[String],
        listings: &[SlskdDirectoryListing],
    ) -> Result<Self, DownloadError> {
        let listing = listings
            .iter()
            .find(|listing| dir_names_match(remote_dir, &listing.name))
            .ok_or_else(|| DownloadError::CopyRefused {
                reason: FOLDER_NOT_LISTED.to_owned(),
                fault: CopyFault::Peer,
            })?;
        let mut batch = Self::of_folder(AlbumFolder::of(remote_dir), listing)?;
        let wanted: BTreeSet<String> = names
            .iter()
            .map(|name| join_remote_path(&listing.name, name))
            .collect();
        batch.files.retain(|file| wanted.contains(&file.filename));
        if batch.files.len() == names.len() {
            Ok(batch)
        } else {
            Err(DownloadError::CopyRefused {
                reason: FILE_NOT_LISTED.to_owned(),
                fault: CopyFault::Peer,
            })
        }
    }

    fn of_folder(
        folder: AlbumFolder<'_>,
        listing: &SlskdDirectoryListing,
    ) -> Result<Self, DownloadError> {
        listing
            .files
            .iter()
            .filter(|file| is_audio(&file.filename))
            .filter_map(|file| {
                if is_bare_name(&file.filename) {
                    // The search left a file with a control character out of the
                    // count its match recorded, so it must not count here either.
                    (!slsk::has_control_char(&file.filename)).then(|| {
                        Ok(EnqueueFile {
                            filename: join_remote_path(&listing.name, &file.filename),
                            size: file.size,
                        })
                    })
                } else {
                    Some(Err(DownloadError::CopyRefused {
                        fault: CopyFault::Peer,
                        // The peer-authored filename is kept out of the message so
                        // no attacker-controlled text reaches a log or the UI.
                        reason:
                            "the peer directory listing contained a path-traversal-shaped filename"
                                .to_owned(),
                    }))
                }
            })
            .collect::<Result<Vec<_>, DownloadError>>()
            .map(|files| Self {
                destination: folder.destination(),
                files,
            })
    }
}

struct AlbumDownloads {
    album: String,
    files: Vec<SlskdFile>,
}

impl AlbumDownloads {
    fn group(directories: Vec<SlskdDirectoryDownloads>) -> Vec<Self> {
        directories
            .into_iter()
            .fold(Vec::<Self>::new(), |mut albums, directory| {
                let album = AlbumFolder::of(&directory.directory).album().to_owned();
                match albums.iter_mut().find(|known| known.album == album) {
                    Some(known) => known.files.extend(directory.files),
                    None => albums.push(Self {
                        album,
                        files: directory.files,
                    }),
                }
                albums
            })
    }
}

struct BatchFile {
    name: String,
    size: u64,
}

struct BatchFolder {
    folder: PathBuf,
    files: Vec<BatchFile>,
}

#[derive(Default)]
struct Completions {
    newest_first: Vec<SlskdFileComplete>,
}

impl Completions {
    fn written_by<'events>(
        &'events self,
        id: &str,
        destination: &str,
        batch_ids: &[&str],
    ) -> Written<'events> {
        self.newest_first
            .iter()
            .position(|completion| completion.is_by(id))
            .and_then(|at| self.newest_first.split_at_checked(at))
            .and_then(|(newer, rest)| rest.first().map(|own| (newer, own)))
            .and_then(|(newer, own)| own.name_in(destination).map(|name| (newer, own, name)))
            .map_or(Written::Unnamed, |(newer, own, name)| {
                match newer
                    .iter()
                    .find(|later| later.local_filename == own.local_filename)
                {
                    None => Written::File(name),
                    Some(later) if batch_ids.iter().any(|batch_id| later.is_by(batch_id)) => {
                        Written::ByAnotherRecord
                    }
                    Some(_later) => Written::Rewritten(name),
                }
            })
    }
}

enum Written<'events> {
    File(&'events str),
    Unnamed,
    Rewritten(&'events str),
    // A newer record of the same batch completed the path, and deletes it.
    ByAnotherRecord,
}

enum FileOutcome {
    Gone,
    Left { path: PathBuf, reason: LeftReason },
    Failed(String),
}

enum LeftReason {
    Rewritten,
    SizeMismatch {
        on_disk_bytes: u64,
        record_bytes: u64,
    },
}

#[derive(Default)]
struct DiskReport {
    files: Vec<FileOutcome>,
    prune_failures: Vec<String>,
}

impl DiskReport {
    fn refusing(files: &[BatchFile], refusal: &str) -> Self {
        Self {
            files: files
                .iter()
                .map(|_file| FileOutcome::Failed(refusal.to_owned()))
                .collect(),
            prune_failures: Vec::new(),
        }
    }

    fn merged(mut self, other: Self) -> Self {
        self.files.extend(other.files);
        self.prune_failures.extend(other.prune_failures);
        self
    }

    fn into_result(self) -> Result<(), DiskFailure> {
        let files = summarise_deletes(
            "Soulseek file delete(s)",
            self.files
                .into_iter()
                .map(|outcome| match outcome {
                    FileOutcome::Gone | FileOutcome::Left { .. } => Ok(()),
                    FileOutcome::Failed(reason) => Err(reason),
                })
                .collect(),
        )
        .err();
        let prunes = self.prune_failures.last().map(|last| {
            format!(
                "{} batch folder(s) could not be removed; last: {last}",
                self.prune_failures.len()
            )
        });
        match (files, prunes) {
            (None, None) => Ok(()),
            (Some(files), prunes) => Err(DiskFailure::Files { files, prunes }),
            (None, Some(prunes)) => Err(DiskFailure::Prunes(prunes)),
        }
    }
}

enum DiskFailure {
    NoDownloadsDir,
    Task(String),
    Files {
        files: String,
        prunes: Option<String>,
    },
    Prunes(String),
    Events(DownloadError),
}

impl DiskFailure {
    fn describe(&self) -> String {
        match self {
            Self::NoDownloadsDir => {
                "the Soulseek client has no configured downloads directory, so the batch's files cannot be located"
                    .to_owned()
            }
            Self::Task(reason) => format!("the Soulseek file-delete task failed: {reason}"),
            Self::Files { files, prunes } => prunes
                .as_ref()
                .map_or_else(|| files.clone(), |prunes| format!("{files}; {prunes}")),
            Self::Prunes(prunes) => {
                format!("every batch file is deleted or deliberately left, but {prunes}")
            }
            Self::Events(err) => {
                format!("slskd's completion events could not be read to name the batch's files: {err}")
            }
        }
    }

    const fn records_kept(&self) -> &'static str {
        match self {
            Self::NoDownloadsDir => "its transfer records were kept",
            Self::Task(_) | Self::Events(_) => {
                "kept the batch's transfer records so a retry can find its files"
            }
            Self::Files { .. } => {
                "kept the batch's transfer records so a retry can find the files left"
            }
            Self::Prunes(_) => "kept the batch's transfer records so a retry can remove the folder",
        }
    }
}

fn status_class(status: StatusCode) -> &'static str {
    if status.is_client_error() {
        CLIENT_ERROR
    } else if status.is_server_error() {
        SERVER_ERROR
    } else {
        OTHER_STATUS
    }
}

fn counted_files(count: usize) -> String {
    format!("{count} {}", if count == 1 { FILE } else { FILES })
}

// A timeout on an established connection is slskd still waiting on the peer, so it is the peer's failure, not slskd's; a refused connection or a connect timeout is slskd itself.
fn map_listing_send_error(err: reqwest::Error) -> DownloadError {
    // The connect phase is bounded by the client's connect timeout, far inside `LISTING_TIMEOUT`, so the request timeout can only fire once connected.
    if err.is_timeout() && !err.is_connect() {
        tracing::debug!("slskd's folder listing timed out on an established connection");
        DownloadError::CopyRefused {
            reason: PEER_SILENT.to_owned(),
            fault: CopyFault::Peer,
        }
    } else {
        DownloadError::of_http(HttpError::from(err))
    }
}

// An album batch enqueues only the files the import can land.
fn is_audio(filename: &str) -> bool {
    let name = filename.rsplit(SEPARATORS).next().unwrap_or(filename);
    AudioFormat::of_file_name(name).is_some()
}

/// Whether `name` is one plain path component: not empty, not `.` or `..`,
/// and holding neither `/` nor `\`.
#[must_use]
pub fn is_bare_name(name: &str) -> bool {
    // A peer listing a name with a separator or a traversal segment would
    // otherwise point the enqueue at an arbitrary remote path.
    !name.is_empty() && !name.contains(SEPARATORS) && name != "." && name != ".."
}

// slskd's directory endpoint returns each file's name RELATIVE to the requested folder, while the transfers enqueue endpoint wants the FULL remote path.
fn join_remote_path(remote_dir: &str, filename: &str) -> String {
    let dir = remote_dir.trim_end_matches(SEPARATORS);
    format!(r"{dir}\{filename}")
}

// The comparison is otherwise exact, since a peer response is untrusted and a near-miss is refused rather than guessed at.
fn dir_names_match(requested: &str, listing_name: &str) -> bool {
    requested.trim_end_matches(SEPARATORS) == listing_name.trim_end_matches(SEPARATORS)
}

/// Whether `external_id` is a Soulseek batch handle (`slsk://<peer>/<folder>`)
/// rather than another client's handle, such as a qBittorrent info-hash.
#[must_use]
pub fn is_soulseek_handle(external_id: &str) -> bool {
    external_id.starts_with(slsk::SCHEME)
}

// slskd paths are Windows-style, and slskd itself splits on both when it names local files.
fn last_component(path: &str) -> &str {
    path.rsplit(SEPARATORS).next().unwrap_or(path)
}

fn transfer_ids<'dirs>(
    directories: &'dirs [&SlskdDirectoryDownloads],
) -> impl Iterator<Item = &'dirs str> + use<'dirs> {
    directories
        .iter()
        .flat_map(|directory| &directory.files)
        .map(|file| file.id.as_str())
}

// `None` when a record's end does not read: no page bound then covers it.
fn earliest_end(files: &[&SlskdFile]) -> Option<Timestamp> {
    files
        .iter()
        .map(|file| file.time(TimeField::Ended))
        .collect::<Option<Vec<_>>>()
        .and_then(|ends| ends.into_iter().min())
}

fn summarise_deletes(what: &str, outcomes: Vec<Result<(), String>>) -> Result<(), String> {
    let total = outcomes.len();
    let failures: Vec<String> = outcomes.into_iter().filter_map(Result::err).collect();
    failures.last().map_or(Ok(()), |last| {
        Err(format!(
            "{} of {total} {what} failed; last: {last}",
            failures.len()
        ))
    })
}

// An unresolvable `root` refuses them all: containment that cannot be proven is never assumed.
fn delete_batch_files_blocking(root: &Path, folders: &[BatchFolder]) -> DiskReport {
    match std::fs::canonicalize(root) {
        Ok(canonical_root) => folders
            .iter()
            .map(|batch| delete_folder_files_blocking(&canonical_root, batch))
            .fold(DiskReport::default(), DiskReport::merged),
        Err(err) => {
            let refusal = format!("downloads directory `{}`: {err}", path_excerpt(root));
            folders
                .iter()
                .map(|batch| DiskReport::refusing(&batch.files, &refusal))
                .fold(DiskReport::default(), DiskReport::merged)
        }
    }
}

fn delete_folder_files_blocking(canonical_root: &Path, batch: &BatchFolder) -> DiskReport {
    if batch.files.is_empty() {
        return DiskReport::default();
    }
    let folder = match confine_folder_blocking(canonical_root, &batch.folder) {
        Ok(Some(folder)) => folder,
        Ok(None) => return DiskReport::default(),
        Err(refusal) => return DiskReport::refusing(&batch.files, &refusal),
    };
    DiskReport {
        files: batch
            .files
            .iter()
            .map(|file| delete_batch_file_blocking(&folder, file))
            .collect(),
        prune_failures: prune_emptied_dirs_blocking(canonical_root, &folder)
            .err()
            .into_iter()
            .collect(),
    }
}

// A symlinked folder is refused rather than followed, and so is one that resolves outside the root or onto the root itself.
fn confine_folder_blocking(
    canonical_root: &Path,
    folder: &Path,
) -> Result<Option<PathBuf>, String> {
    confine::within_blocking(canonical_root, folder, Entry::Directory)
        .map(|confined| confined.map(|confined| confined.path))
        .map_err(|refusal| refusal.to_string())
}

// A symlink or other non-regular entry holds none of the batch's bytes and is
// unlinked as the entry itself without a size check: measuring a link's target
// would mean following it.
fn delete_batch_file_blocking(folder: &Path, file: &BatchFile) -> FileOutcome {
    let target = folder.join(&file.name);
    let left = |reason| FileOutcome::Left {
        path: target.clone(),
        reason,
    };
    match std::fs::symlink_metadata(&target) {
        Err(err) if err.kind() == ErrorKind::NotFound => FileOutcome::Gone,
        Err(err) => FileOutcome::Failed(format!("`{}`: {err}", path_excerpt(&target))),
        Ok(metadata) if metadata.is_dir() => FileOutcome::Failed(format!(
            "`{}` is a directory, not a batch file",
            path_excerpt(&target)
        )),
        Ok(metadata) if metadata.is_file() && metadata.len() != file.size => {
            left(LeftReason::SizeMismatch {
                on_disk_bytes: metadata.len(),
                record_bytes: file.size,
            })
        }
        Ok(_metadata) => match std::fs::remove_file(&target) {
            Err(err) if err.kind() != ErrorKind::NotFound => {
                FileOutcome::Failed(format!("`{}`: {err}", path_excerpt(&target)))
            }
            _ => FileOutcome::Gone,
        },
    }
}

// Remove `start` and each parent it leaves empty, bottom-up, stopping at the first directory that still holds something and never removing `canonical_root` itself.
fn prune_emptied_dirs_blocking(canonical_root: &Path, start: &Path) -> Result<(), String> {
    let mut dir = start;
    while dir != canonical_root && dir.starts_with(canonical_root) {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => return Ok(()),
            Err(err) => return Err(format!("`{}`: {err}", path_excerpt(dir))),
        }
        let Some(parent) = dir.parent() else {
            return Ok(());
        };
        dir = parent;
    }
    Ok(())
}

fn aggregate_state(files: &[SlskdFile], now: Timestamp) -> QueueState {
    // An empty file set (a directory node whose `files` array is absent/empty) is
    // NON-terminal: reading it Completed/0-bytes would fire the import on nothing.
    // Queued never triggers an import,
    // and is never stall-eligible.
    if files.is_empty() {
        return QueueState::Queued;
    }
    let states: Vec<FileState> = files.iter().map(|file| file_state_at(file, now)).collect();
    if states.contains(&FileState::Downloading) {
        QueueState::Downloading
    } else if states.contains(&FileState::Waiting) && !waited_out(files, now) {
        QueueState::Queued
    } else {
        ended_state(states.into_iter().filter_map(FileState::ended_outcome))
    }
}

fn ended_state<I>(outcomes: I) -> QueueState
where
    I: IntoIterator<Item = TransferOutcome>,
{
    match TransferFailures::of(outcomes) {
        None => QueueState::Completed,
        Some(failures) if failures.any_transferred() => QueueState::PartiallyCompleted { failures },
        Some(failures) => QueueState::Undelivered { failures },
    }
}

fn file_state_at(file: &SlskdFile, now: Timestamp) -> FileState {
    let state = map_file_state(&file.state);
    let held_for_retry = state == FileState::Ended(TransferOutcome::TimedOut)
        && file
            .time(TimeField::Ended)
            .is_some_and(|ended| now.duration_since(ended) < TIMED_OUT_RETRY_DELAY);
    if held_for_retry {
        FileState::Waiting
    } else {
        state
    }
}

// A batch none of whose times reads never waits out: an unreadable time must
// not give up on a peer.
fn waited_out(files: &[SlskdFile], now: Timestamp) -> bool {
    let first_request = files
        .iter()
        .filter_map(|file| file.time(TimeField::Requested))
        .min();
    let asked_again = |file: &SlskdFile| {
        first_request
            .zip(file.time(TimeField::Requested))
            .is_some_and(|(first, requested)| {
                TIMED_OUT_RETRY_DELAY <= requested.duration_since(first)
            })
    };
    let first_request_waits = files
        .iter()
        .any(|file| !asked_again(file) && map_file_state(&file.state) == FileState::Waiting);
    files
        .iter()
        .filter(|file| !(first_request_waits && asked_again(file)))
        .flat_map(|file| TimeField::ALL.map(|field| file.time(field)))
        .flatten()
        .max()
        .is_some_and(|last| PEER_QUEUE_WAIT <= now.duration_since(last))
}

fn parse_slskd_time(text: &str) -> Result<Timestamp, TimeError> {
    text.parse::<Timestamp>().or_else(|_not_rfc3339| {
        DateTime::strptime(SLSKD_UTC_WITHOUT_OFFSET, text)
            .and_then(|at| at.to_zoned(TimeZone::UTC))
            .map(|at| at.timestamp())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeField {
    Requested,
    Enqueued,
    Started,
    Ended,
}

impl TimeField {
    const ALL: [Self; 4] = [Self::Requested, Self::Enqueued, Self::Started, Self::Ended];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileState {
    Waiting,
    Downloading,
    Ended(TransferOutcome),
}

impl FileState {
    const fn ended_outcome(self) -> Option<TransferOutcome> {
        match self {
            Self::Waiting => Some(TransferOutcome::LeftWaiting),
            Self::Downloading => None,
            Self::Ended(outcome) => Some(outcome),
        }
    }
}

// slskd's state is a comma/space-joined bitflag set such as
// `"Completed, Succeeded"` or `"Queued, Remotely"`.
fn map_file_state(state: &str) -> FileState {
    const FAILURES: [(&str, TransferOutcome); 5] = [
        ("Rejected", TransferOutcome::Rejected),
        ("TimedOut", TransferOutcome::TimedOut),
        ("Cancelled", TransferOutcome::Cancelled),
        ("Aborted", TransferOutcome::Aborted),
        ("Errored", TransferOutcome::Failed),
    ];
    let has = |token: &str| {
        state
            .split(|c: char| c == ',' || c.is_whitespace())
            .any(|part| part.eq_ignore_ascii_case(token))
    };
    if has("Completed") {
        FileState::Ended(if has("Succeeded") {
            TransferOutcome::Transferred
        } else {
            FAILURES
                .iter()
                .find(|(flag, _)| has(flag))
                .map_or(TransferOutcome::Failed, |(_, outcome)| *outcome)
        })
    } else if has("InProgress") || has("Initializing") {
        FileState::Downloading
    } else {
        // Requested / Queued (Locally | Remotely), and any not-yet-terminal flag.
        FileState::Waiting
    }
}

#[derive(Debug, Serialize)]
struct DirectoryRequest<'a> {
    directory: &'a str,
}

#[derive(Debug, Deserialize)]
struct SlskdDirectoryListing {
    #[serde(default)]
    name: String,
    #[serde(default)]
    files: Vec<SlskdFile>,
}

#[derive(Debug, Serialize)]
struct EnqueueFile {
    filename: String,
    size: u64,
}

#[derive(Debug, Serialize)]
struct BatchRequest<'req> {
    username: &'req str,
    files: &'req [EnqueueFile],
    options: BatchOptions<'req>,
}

#[derive(Debug, Serialize)]
struct BatchOptions<'req> {
    destination: &'req str,
}

#[derive(Debug, Deserialize)]
struct BatchEnqueued {
    batch: EnqueuedBatch,
    failures: Vec<EnqueueFailure>,
}

impl BatchEnqueued {
    fn transfer_ids(&self) -> impl Iterator<Item = String> + use<'_> {
        self.batch
            .transfers
            .iter()
            .map(|transfer| transfer.id.clone())
    }

    fn refusal(&self, files: usize) -> Result<(), DownloadError> {
        let refused: Vec<&str> = self
            .failures
            .iter()
            .map(|failure| failure.message.as_str())
            .filter(|message| *message != ALREADY_QUEUED)
            .collect();
        if refused.is_empty() {
            Ok(())
        } else {
            Err(not_queued(&refused, files))
        }
    }
}

// Counted by kind in a fixed vocabulary: slskd's messages can repeat text a
// peer chose, so they reach only the DEBUG log, never the reason a grab stores
// and shows.
fn not_queued(refused: &[&str], files: usize) -> DownloadError {
    let messages: BTreeSet<String> = refused
        .iter()
        .map(|message| redact::log_excerpt(message))
        .collect();
    tracing::debug!(
        messages = ?messages.iter().take(LOGGED_FAILURE_MESSAGES).collect::<Vec<_>>(),
        "slskd did not queue some files of a Soulseek folder"
    );
    let (errors, others): (Vec<&&str>, Vec<&&str>) = refused
        .iter()
        .partition(|message| message.starts_with(ENQUEUE_ERROR_PREFIX));
    let kinds: Vec<String> = [
        (errors.len(), FAILED_TO_ENQUEUE),
        (others.len(), REFUSED_OTHERWISE),
    ]
    .into_iter()
    .filter(|(count, _kind)| 0 < *count)
    .map(|(count, kind)| format!("{count} {kind}"))
    .collect();
    DownloadError::CopyRefused {
        fault: CopyFault::Peer,
        reason: format!(
            "none of {} queued: slskd refused {} ({})",
            counted_files(files),
            refused.len(),
            kinds.join(", ")
        ),
    }
}

#[derive(Debug, Deserialize)]
struct EnqueuedBatch {
    transfers: Vec<EnqueuedTransfer>,
}

#[derive(Debug, Deserialize)]
struct EnqueuedTransfer {
    id: String,
}

#[derive(Debug, Deserialize)]
struct EnqueueFailure {
    message: String,
}

#[derive(Debug, Deserialize)]
struct SlskdUserDownloads {
    username: String,
    #[serde(default)]
    directories: Vec<SlskdDirectoryDownloads>,
}

#[derive(Debug, Deserialize)]
struct SlskdDirectoryDownloads {
    directory: String,
    #[serde(default)]
    files: Vec<SlskdFile>,
}

#[derive(Debug, Deserialize)]
struct SlskdFile {
    #[serde(default)]
    id: String,
    filename: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    size: u64,
    #[serde(rename = "bytesTransferred", default)]
    bytes_transferred: u64,
    // slskd reports averageSpeed as a computed float (bytes/sec), not an
    // integer; deserialize as f64 and round at the aggregation site.
    #[serde(rename = "averageSpeed", default)]
    average_speed: f64,
    #[serde(rename = "requestedAt", default)]
    requested_at: Option<String>,
    #[serde(rename = "enqueuedAt", default)]
    enqueued_at: Option<String>,
    #[serde(rename = "startedAt", default)]
    started_at: Option<String>,
    #[serde(rename = "endedAt", default)]
    ended_at: Option<String>,
}

impl SlskdFile {
    fn succeeded(&self) -> bool {
        map_file_state(&self.state) == FileState::Ended(TransferOutcome::Transferred)
    }

    // A time that reads in neither slskd form is left out and logged at DEBUG:
    // it would repeat for the same record on every queue read.
    fn time(&self, field: TimeField) -> Option<Timestamp> {
        let text = match field {
            TimeField::Requested => &self.requested_at,
            TimeField::Enqueued => &self.enqueued_at,
            TimeField::Started => &self.started_at,
            TimeField::Ended => &self.ended_at,
        };
        text.as_deref().and_then(|text| {
            parse_slskd_time(text)
                .inspect_err(|err| {
                    tracing::debug!(
                        transfer_id = %redact::log_excerpt(&self.id),
                        field = ?field,
                        error = %err,
                        "a slskd transfer time reads in neither form; leaving it out of the batch's peer-queue day"
                    );
                })
                .ok()
        })
    }
}

// slskd's event record; `data` is the event's own JSON, held as a string.
#[derive(Debug, Deserialize)]
struct SlskdEvent {
    timestamp: String,
    #[serde(rename = "type")]
    kind: String,
    data: String,
}

impl SlskdEvent {
    fn time(&self) -> Option<Timestamp> {
        parse_slskd_time(&self.timestamp).ok()
    }

    fn completion(&self) -> Result<SlskdFileComplete, DownloadError> {
        SlskdCall::Events.decode(self.data.as_bytes())
    }
}

#[derive(Debug, Deserialize)]
struct SlskdFileComplete {
    #[serde(rename = "localFilename")]
    local_filename: String,
    transfer: SlskdCompletedTransfer,
}

impl SlskdFileComplete {
    // slskd writes transfer ids in either case.
    fn is_by(&self, id: &str) -> bool {
        self.transfer.id.eq_ignore_ascii_case(id)
    }

    // Only a bare last component in a folder ending in the record's
    // destination is taken: the delete joins it to the folder cider
    // reconstructs, never to slskd's path.
    fn name_in(&self, destination: &str) -> Option<&str> {
        self.local_filename
            .rsplit_once(SEPARATORS)
            .filter(|(parent, name)| {
                parent
                    .strip_suffix(destination)
                    .is_some_and(|above| above.ends_with(SEPARATORS))
                    && sanitise_component(name) == *name
            })
            .map(|(_parent, name)| name)
    }
}

#[derive(Debug, Deserialize)]
struct SlskdCompletedTransfer {
    id: String,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use cider_common::base_url::BaseUrl;
    use cider_common::path::sanitise_component;
    use cider_core::SoulseekMatch;
    use cider_http::egress::EgressGuard;
    use cider_http::error::HttpError;
    use cider_http::test_util;
    use jiff::{SignedDuration, Timestamp};
    use serde_json::Value;
    use tempfile::TempDir;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{
        AlbumFolder, DiskReport, FILE_NOT_LISTED, FOLDER_NOT_LISTED, FileOutcome, FileState,
        PEER_SILENT, PeerFile, SlskAddress, SlskdFile, SoulseekClient, aggregate_state, is_audio,
        is_bare_name, is_soulseek_handle, last_component, map_file_state, parse_slskd_time,
    };
    use crate::client::{
        Connection, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
        EnqueueRequest, FileSelection, NetworkSession as _, QueueItem, QueueState, ReleaseUrl,
        TransferFailures, TransferOutcome, WantedFiles, WrongService,
    };
    use crate::path_mapping::PathMappings;

    const AUDIO: &[u8] = b"audio";
    const RELEASE_TITLE: &str = "Some Artist - Some Album";
    const BATCHES: &str = "/api/v0/transfers/downloads/batches";
    const PEER_ENQUEUE: &str = "/api/v0/transfers/downloads/peer";
    const SLSKD_MARK: &str = "MARK_SLSKD_ANSWER";

    fn client_for(server: &MockServer) -> SoulseekClient {
        client_with_dir(server, None)
    }

    fn client_with_dir(server: &MockServer, downloads_dir: Option<PathBuf>) -> SoulseekClient {
        client_full(server, downloads_dir, PathMappings::default())
    }

    fn client_full(
        server: &MockServer,
        downloads_dir: Option<PathBuf>,
        path_mappings: PathMappings,
    ) -> SoulseekClient {
        SoulseekClient::create(
            DownloadClientId::new(1),
            "slskd".to_owned(),
            BaseUrl::parse(&server.uri()).expect("url"),
            Some("k".to_owned()),
            downloads_dir,
            path_mappings,
            test_util::open_egress(),
        )
        .expect("create")
    }

    fn file(state: &str, size: u64, transferred: u64) -> SlskdFile {
        SlskdFile {
            id: "id".to_owned(),
            filename: "a.flac".to_owned(),
            state: state.to_owned(),
            size,
            bytes_transferred: transferred,
            average_speed: 0.0,
            requested_at: None,
            enqueued_at: None,
            started_at: None,
            ended_at: None,
        }
    }

    fn now() -> Timestamp {
        parse_slskd_time("2026-11-11T12:00:00Z").expect("fixture instant")
    }

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }

    fn slskd_time(ago: SignedDuration) -> String {
        (now() - ago).strftime("%Y-%m-%dT%H:%M:%S%.6f").to_string()
    }

    fn slskd_time_ago(ago: SignedDuration) -> String {
        (Timestamp::now() - ago)
            .strftime("%Y-%m-%dT%H:%M:%S%.6f")
            .to_string()
    }

    fn requested(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
        SlskdFile {
            requested_at: Some(slskd_time(ago)),
            ..file
        }
    }

    fn ended(file: SlskdFile, ago: SignedDuration) -> SlskdFile {
        SlskdFile {
            ended_at: Some(slskd_time(ago)),
            ..file
        }
    }

    fn failures(outcomes: &[TransferOutcome]) -> TransferFailures {
        TransferFailures::of(outcomes.iter().copied()).expect("a failure among the outcomes")
    }

    fn batch_external_id(peer: &str, dir: &str) -> String {
        SlskAddress::folder(peer.to_owned(), dir).client_handle()
    }

    fn split_external_id(external_id: &str) -> Option<(String, String)> {
        SlskAddress::parse(external_id).map(|address| (address.peer, address.path))
    }

    fn matching(audio_files: u32, folders: &[&str]) -> SoulseekMatch {
        SoulseekMatch::of_folders(
            audio_files,
            folders.iter().map(|folder| (*folder).to_owned()).collect(),
        )
        .expect("a match names a folder")
    }

    fn peer_folder(peer: &str, dir: &str, audio_files: Option<u32>) -> EnqueueRequest {
        EnqueueRequest {
            release_url: ReleaseUrl::PeerFolder {
                peer: peer.to_owned(),
                remote_dir: dir.to_owned(),
            },
            title: RELEASE_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: audio_files.map(|count| matching(count, &[dir])),
        }
    }

    fn disc_split(dir: &str, audio_files: u32, folders: &[&str]) -> EnqueueRequest {
        EnqueueRequest {
            soulseek_match: Some(matching(audio_files, folders)),
            ..peer_folder("peer", dir, None)
        }
    }

    fn peer_file(peer: &str, dir: &str, file: &str) -> EnqueueRequest {
        EnqueueRequest {
            files: FileSelection::Only(WantedFiles::one(file.to_owned())),
            ..peer_folder(peer, dir, Some(1))
        }
    }

    #[test]
    fn an_album_folder_is_named_by_its_last_component_its_disc_folders_by_the_album() {
        assert_eq!(
            [
                "Artist - Album",
                "Artist - Album",
                "Artist - Album",
                "Artist - Album"
            ],
            [
                AlbumFolder::of(r"@@share\Music\Artist - Album").name(),
                AlbumFolder::of("Share/Artist - Album/").name(),
                AlbumFolder::of(r"@@share\Artist - Album\CD2").name(),
                AlbumFolder::of("Artist - Album").name(),
            ],
            "a folder's name is its last component, a disc folder's its album folder's",
        );
    }

    #[test]
    fn maps_each_slskd_file_state() {
        assert_eq!(FileState::Waiting, map_file_state("Requested"));
        assert_eq!(FileState::Waiting, map_file_state("Queued, Remotely"));
        assert_eq!(FileState::Waiting, map_file_state("Queued, Locally"));
        assert_eq!(FileState::Downloading, map_file_state("Initializing"));
        assert_eq!(FileState::Downloading, map_file_state("InProgress"));
        for (flags, outcome) in [
            ("Succeeded", TransferOutcome::Transferred),
            ("Errored", TransferOutcome::Failed),
            ("Rejected", TransferOutcome::Rejected),
            ("TimedOut", TransferOutcome::TimedOut),
            ("Cancelled", TransferOutcome::Cancelled),
            ("Aborted", TransferOutcome::Aborted),
        ] {
            assert_eq!(
                FileState::Ended(outcome),
                map_file_state(&format!("Completed, {flags}")),
                "Completed|{flags} ends as {outcome:?}",
            );
        }
    }

    #[test]
    fn batch_completes_only_when_every_file_succeeds() {
        let files = vec![
            file("Completed, Succeeded", 100, 100),
            file("Completed, Succeeded", 100, 100),
        ];
        assert_eq!(QueueState::Completed, aggregate_state(&files, now()));
    }

    #[test]
    fn a_batch_whose_every_file_failed_is_undelivered_naming_each_failure() {
        let files = vec![
            file("Completed, Rejected", 100, 0),
            file("Completed, Rejected", 100, 0),
            file("Completed, Errored", 100, 20),
        ];
        assert_eq!(
            vec![Some(
                "no file transferred: 2 rejected by the peer, 1 failed".to_owned()
            )],
            undelivered(vec![aggregate_state(&files, now())]),
            "a batch whose every file ended failed is undelivered, counting why",
        );
    }

    #[test]
    fn a_batch_that_ended_with_some_files_failed_is_partially_completed() {
        let files = vec![
            file("Completed, Succeeded", 100, 100),
            file("Completed, Cancelled", 100, 20),
        ];
        assert_eq!(
            QueueState::PartiallyCompleted {
                failures: failures(&[TransferOutcome::Transferred, TransferOutcome::Cancelled]),
            },
            aggregate_state(&files, now()),
            "a batch that ended with one file succeeded and one failed is partially completed",
        );
    }

    #[test]
    fn transfer_failures_read_as_one_sentence_counting_each_kind() {
        assert_eq!(
            vec![
                "2 of 4 files did not transfer: 1 rejected by the peer, 1 still waiting in the peer's queue"
                    .to_owned(),
                "no file transferred: 2 timed out".to_owned(),
            ],
            vec![
                failures(&[
                    TransferOutcome::Transferred,
                    TransferOutcome::LeftWaiting,
                    TransferOutcome::Rejected,
                    TransferOutcome::Transferred,
                ])
                .to_string(),
                failures(&[TransferOutcome::TimedOut, TransferOutcome::TimedOut]).to_string(),
            ],
        );
        assert_eq!(
            None,
            TransferFailures::of([TransferOutcome::Transferred]),
            "a batch whose every file transferred has no failures",
        );
    }

    #[test]
    fn a_failed_file_does_not_end_a_batch_whose_other_files_are_in_flight() {
        let files = vec![
            file("Completed, Succeeded", 100, 100),
            file("Completed, Aborted", 100, 20),
            file("InProgress", 100, 40),
        ];
        assert_eq!(
            QueueState::Downloading,
            aggregate_state(&files, now()),
            "a batch with a file still in flight is downloading despite a failed file",
        );
    }

    #[test]
    fn a_failed_file_and_one_the_peer_still_queues_wait_on_the_peer() {
        let files = vec![
            requested(
                file("Completed, Rejected", 100, 0),
                SignedDuration::from_hours(2),
            ),
            requested(
                file("Queued, Remotely", 100, 0),
                SignedDuration::from_hours(2),
            ),
        ];
        assert_eq!(
            QueueState::Queued,
            aggregate_state(&files, now()),
            "a batch whose peer still queues a file waits for it, never on the stall clock",
        );
    }

    #[test]
    fn a_batch_the_peer_leaves_queued_for_a_day_keeps_what_arrived() {
        let day = SignedDuration::from_hours(24);
        let files = vec![
            ended(requested(file("Completed, Succeeded", 100, 100), day), day),
            requested(file("Queued, Remotely", 100, 0), day),
        ];
        assert_eq!(
            (
                QueueState::Queued,
                QueueState::PartiallyCompleted {
                    failures: failures(&[
                        TransferOutcome::Transferred,
                        TransferOutcome::LeftWaiting,
                    ]),
                },
            ),
            (
                aggregate_state(&files, now() - SignedDuration::from_secs(1)),
                aggregate_state(&files, now()),
            ),
            "the queued file counts as not delivered once nothing moved for a day",
        );
    }

    #[test]
    fn a_retry_re_request_does_not_restart_the_peer_queue_day() {
        let h = SignedDuration::from_hours;
        let arrived = SlskdFile {
            filename: "01.flac".to_owned(),
            enqueued_at: Some(slskd_time(h(30))),
            started_at: Some(slskd_time(h(30))),
            ..ended(
                requested(file("Completed, Succeeded", 100, 100), h(30)),
                h(29),
            )
        };
        let waiting = SlskdFile {
            filename: "03.flac".to_owned(),
            enqueued_at: Some(slskd_time(h(30))),
            ..requested(file("Queued, Remotely", 100, 0), h(30))
        };
        let asked_again = SlskdFile {
            filename: "02.flac".to_owned(),
            ..requested(file("Requested", 100, 0), SignedDuration::from_mins(1))
        };
        assert_eq!(
            QueueState::PartiallyCompleted {
                failures: failures(&[
                    TransferOutcome::Transferred,
                    TransferOutcome::LeftWaiting,
                    TransferOutcome::LeftWaiting,
                ]),
            },
            aggregate_state(&[arrived, waiting, asked_again], now()),
            "a re-request ends the day its batch would have ended without it",
        );
    }

    #[test]
    fn a_re_request_waits_out_its_day_once_no_file_of_the_first_request_waits() {
        let h = SignedDuration::from_hours;
        let files = |asked_ago| {
            vec![
                ended(
                    requested(file("Completed, Succeeded", 100, 100), h(30)),
                    h(29),
                ),
                requested(file("Requested", 100, 0), asked_ago),
            ]
        };
        assert_eq!(
            (
                QueueState::Queued,
                QueueState::PartiallyCompleted {
                    failures: failures(&[
                        TransferOutcome::Transferred,
                        TransferOutcome::LeftWaiting,
                    ]),
                },
            ),
            (
                aggregate_state(&files(h(23)), now()),
                aggregate_state(&files(h(24)), now()),
            ),
            "the re-requested file waits a day from its request, then counts as not delivered",
        );
    }

    #[test]
    fn a_timed_out_file_is_held_for_its_retry() {
        let files = |ago| {
            vec![
                file("Completed, Succeeded", 100, 100),
                ended(file("Completed, TimedOut", 100, 0), ago),
            ]
        };
        assert_eq!(
            (
                QueueState::Queued,
                QueueState::PartiallyCompleted {
                    failures: failures(&[TransferOutcome::Transferred, TransferOutcome::TimedOut]),
                },
            ),
            (
                aggregate_state(&files(SignedDuration::from_mins(9)), now()),
                aggregate_state(&files(SignedDuration::from_mins(10)), now()),
            ),
            "a timed-out file waits ten minutes for its retry before the batch ends",
        );
    }

    #[test]
    fn an_in_flight_batch_is_downloading_not_completed() {
        let files = vec![
            file("Completed, Succeeded", 100, 100),
            file("InProgress", 100, 40),
        ];
        assert_eq!(QueueState::Downloading, aggregate_state(&files, now()));
    }

    #[test]
    fn an_all_queued_batch_is_queued() {
        let files = vec![file("Queued, Remotely", 100, 0), file("Requested", 100, 0)];
        assert_eq!(QueueState::Queued, aggregate_state(&files, now()));
    }

    #[test]
    fn slskd_timestamps_read_with_or_without_an_offset() {
        let utc = parse_slskd_time("2026-11-08T19:10:34.9865841Z").ok();
        assert_eq!(
            (true, utc, utc, None),
            (
                utc.is_some(),
                parse_slskd_time("2026-11-08T19:10:34.9865841").ok(),
                parse_slskd_time("2026-11-08T21:10:34.9865841+02:00").ok(),
                parse_slskd_time("yesterday").ok(),
            ),
            "an offset-less slskd time is UTC, and text that is no time reads as none",
        );
    }

    #[test]
    fn an_slskd_time_reads_with_up_to_nine_fraction_digits() {
        assert_eq!(
            [
                Some("2026-11-08T19:10:34.9865841Z"),
                Some("2026-11-08T19:10:34Z"),
                Some("2026-11-08T19:10:34.9865841Z"),
                Some("2026-11-08T19:10:34.9865841Z"),
                None,
                None,
                None,
            ]
            .map(|expected| expected.map(instant)),
            [
                "2026-11-08T19:10:34.9865841",
                "2026-11-08T19:10:34",
                "2026-11-08T19:10:34.9865841Z",
                "2026-11-08T21:10:34.9865841+02:00",
                "2026-11-08T19:10:34.1234567891",
                "2026-11-08 19:10:34",
                "",
            ]
            .map(|text| parse_slskd_time(text).ok()),
        );
    }

    #[test]
    fn is_audio_selects_audio_case_and_separator_insensitive() {
        assert!(is_audio(r"Music\Album\01.FLAC"));
        assert!(is_audio("Album/02.mp3"));
        assert!(!is_audio(r"Album\cover.jpg"));
        assert!(!is_audio("Album/notes.nfo"));
        assert!(!is_audio("no-extension"));
    }

    #[test]
    fn safe_listing_name_accepts_bare_components_and_rejects_traversal_shapes() {
        // A legitimate directory-listing entry is a bare filename (the live
        // shape) — including leading-dot and drive-letter-looking names that carry
        // no separator.
        assert!(is_bare_name("01.flac"));
        assert!(is_bare_name("..flac"));
        assert!(is_bare_name("X: The Album.flac"));
        // Anything carrying a separator or a `.`/`..` traversal segment is refused.
        assert!(!is_bare_name(r"..\..\evil.flac"));
        assert!(!is_bare_name("../evil.flac"));
        assert!(!is_bare_name(r"Album\01.flac"));
        assert!(!is_bare_name("Album/01.flac"));
        assert!(!is_bare_name(r"\\server\share\x.flac"));
        assert!(!is_bare_name(r"C:\Windows\x.flac"));
        assert!(!is_bare_name(".."));
        assert!(!is_bare_name("."));
        assert!(!is_bare_name(""));
    }

    #[test]
    fn external_id_round_trips_peer_and_dir() {
        let id = batch_external_id("Peer", r"Music\Album");
        assert_eq!(
            Some(("Peer".to_owned(), r"Music\Album".to_owned())),
            split_external_id(&id)
        );
        assert_eq!(None, split_external_id("magnet:?xt=x"));
    }

    #[test]
    fn only_a_batch_external_id_is_a_soulseek_handle() {
        assert_eq!(
            (true, false),
            (
                is_soulseek_handle(&batch_external_id("Peer", r"Music\Album")),
                is_soulseek_handle("0123456789abcdef0123456789abcdef01234567"),
            )
        );
    }

    #[tokio::test]
    async fn enqueue_lists_filters_audio_and_returns_a_batch_handle() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [
                        {"filename": "01.flac", "size": 100},
                        {"filename": "cover.jpg", "size": 5},
                    ]
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;
        let handle = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("enqueue");
        assert_eq!("slsk://peer/Album", handle.external_id);
    }

    #[tokio::test]
    async fn enqueue_counts_a_file_slskd_already_holds_as_queued() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": [{"filename": r"Album\01.flac", "message": "Skipped: Already in progress"}],
            })))
            .expect(1)
            .mount(&server)
            .await;
        forbid_transfer_deletes(&server, "true").await;

        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("an album grabbed again finds its files queued");
    }

    #[tokio::test]
    async fn enqueue_rejects_a_folder_with_no_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": "cover.jpg", "size": 5}]
                }])),
            )
            .mount(&server)
            .await;
        assert!(matches!(
            client_for(&server)
                .enqueue(peer_folder("peer", "Album", Some(1)))
                .await,
            Err(DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn enqueue_without_a_count_expectation_fails_closed() {
        // The folder listing + batch enqueue BOTH succeed here, so the only thing
        // that can fail this grab is the fail-closed gate refusing a `None`
        // expectation before any I/O. Without the gate this
        // enqueue would return Ok — that is exactly the regression this pins.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": "01.flac", "size": 100}]
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .mount(&server)
            .await;
        assert!(matches!(
            client_for(&server)
                .enqueue(peer_folder("peer", "Album", None))
                .await,
            Err(DownloadError::Rejected { .. })
        ));
    }

    #[tokio::test]
    async fn enqueue_rejects_a_folder_whose_audio_count_drifted() {
        // The peer now shares two audio files; the matcher recorded one. The
        // live count != the expectation, so the batch is refused (the folder was
        // re-shared since the match) and nothing is enqueued.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [
                        {"filename": "Album/01.flac", "size": 100},
                        {"filename": "Album/02.flac", "size": 100},
                    ]
                }])),
            )
            .mount(&server)
            .await;
        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("a drifted folder must be refused");
        let DownloadError::CopyRefused {
            reason,
            fault: CopyFault::Peer,
        } = err
        else {
            panic!("expected CopyRefused (peer), got {err:?}");
        };
        // The returned reason must not echo either the live or the expected count:
        // doing so turns the gate into a two-request oracle for the value that
        // satisfies it. The numbers live on the debug log only.
        assert!(
            !reason.contains(|c: char| c.is_ascii_digit()),
            "drift rejection must not leak any count: {reason}"
        );
    }

    #[tokio::test]
    async fn enqueue_rejects_a_non_peer_folder_release() {
        let server = MockServer::start().await;
        let req = EnqueueRequest {
            release_url: ReleaseUrl::Magnet("magnet:?xt=x".to_owned()),
            title: RELEASE_TITLE.to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: None,
        };
        assert!(matches!(
            client_for(&server).enqueue(req).await,
            Err(DownloadError::Rejected { .. })
        ));
    }

    #[tokio::test]
    async fn enqueue_queues_each_disc_folder_as_a_batch_into_its_disc_folder() {
        let server = MockServer::start().await;
        mount_listing(&server, two_disc_listing()).await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(2)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        let handle = client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                3,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect("both discs are queued");

        assert_eq!(
            batch_external_id("peer", r"Music\Album"),
            handle.external_id,
            "the grab's handle names the album folder, not a disc folder",
        );
        assert_eq!(
            vec![
                serde_json::json!({
                    "username": "peer",
                    "files": [
                        {"filename": r"Music\Album\CD1\01.flac", "size": 100},
                        {"filename": r"Music\Album\CD1\02.flac", "size": 100}
                    ],
                    "options": {"destination": "Album/Disc 1"}
                }),
                serde_json::json!({
                    "username": "peer",
                    "files": [{"filename": r"Music\Album\CD2\01.flac", "size": 100}],
                    "options": {"destination": "Album/Disc 2"}
                }),
            ],
            batch_bodies(&server).await,
            "one batch per disc, in disc order, each into `Disc N` under the album's folder; \
             no batch id, since slskd keeps every batch record and refuses a reused id",
        );
    }

    #[tokio::test]
    async fn enqueue_lists_each_disc_folder_by_itself_when_the_peer_flattens_the_album_folder() {
        let server = MockServer::start().await;
        mount_listing_of(
            &server,
            r"Music\Album",
            serde_json::json!([{"name": r"Music\Album", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "02.flac", "size": 100},
                {"filename": "01.flac", "size": 100}
            ]}]),
            0,
        )
        .await;
        mount_listing_of(
            &server,
            r"Music\Album\CD1",
            serde_json::json!([{"name": r"Music\Album\CD1", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "02.flac", "size": 100}
            ]}]),
            1,
        )
        .await;
        mount_listing_of(
            &server,
            r"Music\Album\CD2",
            serde_json::json!([{"name": r"Music\Album\CD2", "files": [
                {"filename": "01.flac", "size": 100}
            ]}]),
            1,
        )
        .await;
        mount_slskd_batches(&server).await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                3,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect("each disc is queued from its own folder");

        server.verify().await;
        assert_eq!(
            vec![
                serde_json::json!({
                    "username": "peer",
                    "files": [
                        {"filename": r"Music\Album\CD1\01.flac", "size": 100},
                        {"filename": r"Music\Album\CD1\02.flac", "size": 100}
                    ],
                    "options": {"destination": "Album/Disc 1"}
                }),
                serde_json::json!({
                    "username": "peer",
                    "files": [{"filename": r"Music\Album\CD2\01.flac", "size": 100}],
                    "options": {"destination": "Album/Disc 2"}
                }),
            ],
            batch_bodies(&server).await,
            "each disc folder listed by itself names where its files lie; the album folder, \
             whose answer flattens both discs, is never listed",
        );
    }

    #[tokio::test]
    async fn enqueue_queues_only_the_files_of_the_folders_its_match_saw() {
        let server = MockServer::start().await;
        mount_listing_of(
            &server,
            r"Music\Album",
            serde_json::json!([
                {"name": r"Music\Album", "files": [{"filename": "01.flac", "size": 100}]},
                {"name": r"Music\Album\CD1", "files": [{"filename": "02.flac", "size": 100}]}
            ]),
            1,
        )
        .await;
        mount_slskd_batches(&server).await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .enqueue(peer_folder("peer", r"Music\Album", Some(1)))
            .await
            .expect("the folder the match saw is queued");

        assert_eq!(
            vec![serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Album\01.flac", "size": 100}],
                "options": {"destination": "Album"}
            })],
            batch_bodies(&server).await,
            "a nested folder the match did not see is not taken from the answer",
        );
    }

    #[tokio::test]
    async fn enqueue_refuses_a_matched_folder_the_peer_no_longer_lists_and_queues_nothing() {
        let server = MockServer::start().await;
        mount_listing_of(
            &server,
            r"Music\Album\CD1",
            serde_json::json!([{"name": r"Music\Album\CD1", "files": [
                {"filename": "01.flac", "size": 100}
            ]}]),
            1,
        )
        .await;
        mount_listing_of(
            &server,
            r"Music\Album\CD2",
            serde_json::json!([{"name": r"Music\Album\CD3", "files": [
                {"filename": "01.flac", "size": 100}
            ]}]),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        let err = client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                2,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect_err("a matched folder the peer no longer lists refuses the copy");

        server.verify().await;
        assert!(
            matches!(
                &err,
                DownloadError::CopyRefused { reason, fault: CopyFault::Peer }
                    if reason == FOLDER_NOT_LISTED
            ),
            "the copy is refused in cider's own words before any batch: {err:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_refuses_a_copy_whose_folder_listings_together_outlast_the_grab_s_bound() {
        let server = MockServer::start().await;
        mount_slow_listings(&server, Duration::from_millis(150)).await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;
        let mut client = client_for(&server);
        client.listing_timeout = Duration::from_secs(10);
        client.grab_listings_timeout = Duration::from_millis(400);
        let folders: Vec<String> = (1..=20).map(|n| format!(r"Music\Album\CD{n}")).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();

        let result = client
            .enqueue(disc_split(r"Music\Album", 20, &folders))
            .await;

        server.verify().await;
        assert!(
            matches!(
                &result,
                Err(DownloadError::CopyRefused { reason, fault: CopyFault::Peer })
                    if reason == PEER_SILENT
            ),
            "listings each far inside their own timeout but together past the grab's bound are \
             the peer staying silent, and nothing is queued: {result:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_queues_both_discs_when_their_listings_together_stay_inside_the_grab_s_bound() {
        let server = MockServer::start().await;
        for disc in [r"Music\Album\CD1", r"Music\Album\CD2"] {
            mount_listing_of(
                &server,
                disc,
                serde_json::json!([{"name": disc, "files": [{"filename": "01.flac", "size": 1}]}]),
                1,
            )
            .await;
        }
        mount_slskd_batches(&server).await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                2,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect("two listings inside the grab's bound queue the copy");

        assert_eq!(
            vec!["Album/Disc 1", "Album/Disc 2"],
            batch_bodies(&server)
                .await
                .iter()
                .map(|body| body["options"]["destination"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned())
                .collect::<Vec<_>>(),
            "each disc is queued",
        );
    }

    #[tokio::test]
    async fn enqueue_queues_a_single_folder_as_one_batch_into_its_own_folder() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "cover.jpg", "size": 5}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("the folder is queued");

        assert_eq!(
            vec![serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Album\01.flac", "size": 100}],
                "options": {"destination": "Album"}
            })],
            batch_bodies(&server).await,
            "one batch of the folder's audio files into a folder of its own name",
        );
    }

    #[tokio::test]
    async fn enqueue_queues_only_the_files_the_import_lands() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [
                {"filename": "01.mp3", "size": 100},
                {"filename": "01.aiff", "size": 900},
                {"filename": "01.ape", "size": 900},
                {"filename": "01.wv", "size": 900},
                {"filename": "01.dsf", "size": 900},
                {"filename": "01.dff", "size": 900},
                {"filename": "01.aif", "size": 900}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("the folder's one importable file is queued");

        assert_eq!(
            vec![serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Album\01.mp3", "size": 100}],
                "options": {"destination": "Album"}
            })],
            batch_bodies(&server).await,
            "a file the import refuses is never downloaded",
        );
    }

    #[tokio::test]
    async fn enqueue_leaves_out_a_listed_file_with_a_control_character_in_its_name() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [
                {"filename": "01 One.flac", "size": 100},
                {"filename": "02 Don\u{92}t.flac", "size": 100},
                {"filename": "03 Bonus\n.flac", "size": 100}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1", "t2"]))
            .mount(&server)
            .await;

        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(2)))
            .await
            .expect("the folder's two other files are the ones its match counted");

        assert_eq!(
            vec![serde_json::json!({
                "username": "peer",
                "files": [
                    {"filename": r"Album\01 One.flac", "size": 100},
                    {"filename": "Album\\02 Don\u{92}t.flac", "size": 100}
                ],
                "options": {"destination": "Album"}
            })],
            batch_bodies(&server).await,
            "the file with the control character is not queued, a name in an older 8-bit encoding is",
        );
    }

    #[tokio::test]
    async fn enqueue_refuses_a_traversal_shaped_name_that_holds_a_control_character() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [
                {"filename": "01 One.flac", "size": 100},
                {"filename": "..\\evil\n.flac", "size": 100}
            ]}]),
        )
        .await;
        forbid_enqueue(&server).await;

        let refused = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await;

        assert!(
            matches!(
                refused,
                Err(DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    ..
                })
            ),
            "the whole copy is refused, not the one file left out: {refused:?}",
        );
    }

    #[tokio::test]
    async fn enqueue_names_the_destination_only_by_a_sanitised_folder_name() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": r"Music\..", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .mount(&server)
            .await;

        client_for(&server)
            .enqueue(peer_folder("peer", r"Music\..", Some(1)))
            .await
            .expect("the folder is queued");

        let bodies = batch_bodies(&server).await;
        assert_eq!(
            vec!["-"],
            bodies
                .iter()
                .map(|body| body["options"]["destination"]
                    .as_str()
                    .expect("a destination"))
                .collect::<Vec<_>>(),
            "a peer's folder name never reaches the local path as a traversal token",
        );
    }

    #[tokio::test]
    async fn enqueue_refuses_two_disc_folders_of_one_number() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([
                {"name": r"Music\Album", "files": []},
                {"name": r"Music\Album\CD1", "files": [{"filename": "01.flac", "size": 100}]},
                {"name": r"Music\Album\Disc 1", "files": [{"filename": "02.flac", "size": 100}]}
            ]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        let err = client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                2,
                &[r"Music\Album\CD1", r"Music\Album\Disc 1"],
            ))
            .await
            .expect_err("both would land in one local disc folder");
        assert!(
            matches!(
                err,
                DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    ..
                }
            ),
            "two disc folders of one number are a rejection: {err:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_rejects_a_traversal_shaped_file_name_in_a_disc_folder() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([
                {"name": r"Music\Album", "files": []},
                {"name": r"Music\Album\CD1", "files": [{"filename": r"..\01.flac", "size": 100}]}
            ]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        let err = client_for(&server)
            .enqueue(disc_split(r"Music\Album", 1, &[r"Music\Album\CD1"]))
            .await
            .expect_err("a disc folder's names are held to the bare-component rule");
        assert!(
            matches!(
                err,
                DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    ..
                }
            ),
            "a traversal-shaped name in a disc folder is a rejection: {err:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_drops_what_it_queued_when_slskd_refuses_a_file_of_a_later_disc() {
        let server = MockServer::start().await;
        mount_two_disc_enqueue(
            &server,
            ResponseTemplate::new(207).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                          "transfers": [{"id": "t2"}]},
                "failures": [{"filename": r"Music\Album\CD2\02.flac",
                              "message": "Transfer rejected: File not shared."}],
            })),
        )
        .await;
        expect_transfer_deletes(&server, &["t1", "t2"], "true", 1).await;

        let err = client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                3,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect_err("a refused file fails the whole album");

        let DownloadError::CopyRefused {
            reason,
            fault: CopyFault::Peer,
        } = err
        else {
            panic!("a refused file is a rejection: {err:?}");
        };
        assert_eq!(
            "none of 3 files queued: slskd refused 1 (1 refused for another reason)", reason,
            "counted against the album's files by kind, never in slskd's words or the peer's \
             file name",
        );
    }

    #[tokio::test]
    async fn enqueue_never_repeats_slskds_failure_text_in_its_reason() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "02.flac", "size": 100},
                {"filename": "03.flac", "size": 100}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(207).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                          "transfers": [{"id": "t1"}]},
                "failures": [
                    {"filename": r"Album\02.flac", "message": "Error: MARK_PEER_TEXT the peer said no"},
                    {"filename": r"Album\03.flac", "message": "MARK_PEER_TEXT"}
                ],
            })))
            .mount(&server)
            .await;
        expect_transfer_deletes(&server, &["t1"], "true", 1).await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(3)))
            .await
            .expect_err("a folder with files slskd did not queue is not grabbed");

        let DownloadError::CopyRefused {
            reason,
            fault: CopyFault::Peer,
        } = err
        else {
            panic!("a file slskd did not queue is a rejection: {err:?}");
        };
        assert!(
            !reason.contains("MARK_PEER_TEXT"),
            "slskd's failure text never reaches the reason: {reason}"
        );
        assert_eq!(
            "none of 3 files queued: slskd refused 2 (1 failed to enqueue, 1 refused for another \
             reason)",
            reason,
            "each refused file counted by its kind",
        );
    }

    #[tokio::test]
    async fn a_refused_batch_reason_never_repeats_slskds_message_text() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        // slskd 0.26.2 answers an offline peer with 404 and the exception's
        // message, which names the peer, as the body.
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_string("User MARK_SLSKD_TEXT appears to be offline"),
            )
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("a refused batch fails the grab");

        assert!(
            !err.to_string().contains("MARK_SLSKD_TEXT"),
            "the grab's reason never repeats slskd's message text: {err}"
        );
        assert_eq!(
            "download client rejected request: none of 1 file queued: slskd answered the batch \
             with a client error (404 Not Found)",
            err.to_string(),
            "the reason is the status in cider's words",
        );
    }

    #[tokio::test]
    async fn enqueue_fails_when_slskd_refuses_every_file_of_a_folder() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": [{"filename": r"Album\01.flac", "message": "Failed to enqueue"}],
            })))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("an album none of whose files slskd queued is not grabbed");
        assert!(
            matches!(
                err,
                DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    ..
                }
            ),
            "an album slskd queued none of is a rejection: {err:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_fails_on_a_batch_answer_that_leaves_out_its_failures() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer",
                          "transfers": [{"id": "t1"}]},
            })))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("an answer slskd 0.26.2 never sends is not read as every file queued");
        assert_eq!(
            "download client error: slskd took the batch but its answer did not decode (line 1, \
             column 99)",
            err.to_string(),
            "an answer of another shape fails to decode, named in cider's words",
        );
    }

    #[tokio::test]
    async fn enqueue_drops_the_discs_it_queued_on_each_refusal_status() {
        const REJECTED: &str = "download client rejected request: none of 3 files queued: slskd \
                                answered the batch with a client error";
        // 400: an slskd older than 0.26.0, which has no batch route; 404: the
        // peer is offline; 409: a batch id clash, never sent; 429: another
        // enqueue holds slskd's one enqueue slot; 500: slskd failed.
        for (status, expected) in [
            (400, format!("{REJECTED} (400 Bad Request)")),
            (
                401,
                "download client authentication failed: none of 3 files queued: slskd answered \
                 the batch with a client error (401 Unauthorized)"
                    .to_owned(),
            ),
            (404, format!("{REJECTED} (404 Not Found)")),
            (409, format!("{REJECTED} (409 Conflict)")),
            (429, format!("{REJECTED} (429 Too Many Requests)")),
            (
                500,
                "download client unreachable: upstream 500 Internal Server Error: none of 3 files \
                 queued: slskd answered the batch with a server error (500 Internal Server Error)"
                    .to_owned(),
            ),
            (
                302,
                "download client unreachable: upstream 302 Found: none of 3 files queued: slskd \
                 answered the batch with an unexpected status (302 Found)"
                    .to_owned(),
            ),
        ] {
            let answer = ResponseTemplate::new(status).set_body_string(SLSKD_MARK);
            assert_eq!(
                expected,
                refused_two_disc_enqueue(answer).await,
                "{status}: the reason holds the status in cider's words, never slskd's answer",
            );
        }
    }

    #[tokio::test]
    async fn enqueue_drops_the_discs_it_queued_on_an_undecodable_batch_answer() {
        let answer = ResponseTemplate::new(201).set_body_json(serde_json::json!(SLSKD_MARK));
        assert_eq!(
            "download client error: slskd took the batch but its answer did not decode (line 1, \
             column 19)",
            refused_two_disc_enqueue(answer).await,
            "an answer that does not decode is named in cider's words, never serde's quote of it",
        );
    }

    #[tokio::test]
    async fn queue_aggregates_a_batch_and_reports_bytes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100},
                        {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue");
        assert_eq!(1, items.len());
        let item = &items[0];
        assert_eq!("slsk://peer/Album", item.handle.external_id);
        assert_eq!(QueueState::Downloading, item.state);
        assert_eq!(200, item.size_bytes);
        assert_eq!(140, item.downloaded_bytes);
        // content_path is the reconstructed host path; save_path is the dir.
        assert_eq!(PathBuf::from("/downloads/Album"), item.content_path);
        assert_eq!(PathBuf::from("/downloads"), item.save_path);
    }

    #[tokio::test]
    async fn queue_reports_a_batch_whose_reported_sizes_sum_past_u64_max_as_errored() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Huge", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": u64::MAX, "bytesTransferred": u64::MAX},
                        {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 1, "bytesTransferred": 1}
                    ]},
                    {"directory": "Album", "files": [
                        {"id": "f3", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;

        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("the queue reads");

        assert_eq!(
            vec![
                (
                    "slsk://peer/Huge".to_owned(),
                    QueueState::Errored {
                        reason: "slskd reported file sizes that sum past what cider counts"
                            .to_owned(),
                    },
                    0,
                    0,
                ),
                (
                    "slsk://peer/Album".to_owned(),
                    QueueState::Downloading,
                    100,
                    40
                ),
            ],
            items
                .iter()
                .map(|item| (
                    item.handle.external_id.clone(),
                    item.state.clone(),
                    item.size_bytes,
                    item.downloaded_bytes,
                ))
                .collect::<Vec<_>>(),
            "the batch whose sizes overflow is reported errored with no sizes, the other one as \
             it stands",
        );
    }

    #[tokio::test]
    async fn queue_reads_a_batch_a_peer_partly_refused_as_partially_completed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100, "bytesTransferred": 100},
                        {"id": "f2", "filename": "02.flac", "state": "Completed, Rejected", "size": 100, "bytesTransferred": 0}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue");
        assert_eq!(
            vec![(
                "slsk://peer/Album".to_owned(),
                QueueState::PartiallyCompleted {
                    failures: TransferFailures::of([
                        TransferOutcome::Transferred,
                        TransferOutcome::Rejected,
                    ])
                    .expect("one refused file"),
                }
            )],
            items
                .into_iter()
                .map(|item| (item.handle.external_id, item.state))
                .collect::<Vec<_>>(),
            "a batch whose transfers all ended with one refused reads partially completed",
        );
    }

    async fn mount_album(server: &MockServer, files: Value) {
        mount_downloads(
            server,
            serde_json::json!([
                {"username": "peer", "directories": [{"directory": "Album", "files": files}]}
            ]),
        )
        .await;
    }

    fn undelivered(states: Vec<QueueState>) -> Vec<Option<String>> {
        states
            .into_iter()
            .map(|state| match state {
                QueueState::Undelivered { failures } => Some(failures.to_string()),
                _other => None,
            })
            .collect()
    }

    async fn album_state(server: &MockServer) -> Vec<QueueState> {
        client_with_dir(server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue")
            .into_iter()
            .map(|item| item.state)
            .collect()
    }

    #[tokio::test]
    async fn queue_keeps_what_arrived_once_a_peer_left_the_rest_queued_for_a_day() {
        let day_ago = slskd_time_ago(SignedDuration::from_hours(25));
        let server = MockServer::start().await;
        mount_album(
            &server,
            serde_json::json!([
                {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100,
                 "bytesTransferred": 100, "requestedAt": day_ago, "enqueuedAt": day_ago,
                 "startedAt": day_ago, "endedAt": day_ago},
                {"id": "f2", "filename": "02.flac", "state": "Completed, Succeeded", "size": 100,
                 "bytesTransferred": 100, "requestedAt": day_ago, "enqueuedAt": day_ago,
                 "startedAt": day_ago, "endedAt": day_ago},
                {"id": "f3", "filename": "03.flac", "state": "Queued, Remotely", "size": 100,
                 "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago}
            ]),
        )
        .await;
        assert_eq!(
            vec![QueueState::PartiallyCompleted {
                failures: TransferFailures::of([
                    TransferOutcome::Transferred,
                    TransferOutcome::Transferred,
                    TransferOutcome::LeftWaiting,
                ])
                .expect("one file left waiting"),
            }],
            album_state(&server).await,
            "a batch nothing moved in for a day ends, its queued file not delivered",
        );
    }

    #[tokio::test]
    async fn queue_ends_a_batch_no_peer_served_for_a_day_naming_why() {
        let day_ago = slskd_time_ago(SignedDuration::from_hours(25));
        let server = MockServer::start().await;
        mount_album(
            &server,
            serde_json::json!([
                {"id": "f1", "filename": "01.flac", "state": "Queued, Remotely", "size": 100,
                 "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago},
                {"id": "f2", "filename": "02.flac", "state": "Queued, Remotely", "size": 100,
                 "bytesTransferred": 0, "requestedAt": day_ago, "enqueuedAt": day_ago}
            ]),
        )
        .await;
        assert_eq!(
            vec![Some(
                "no file transferred: 2 still waiting in the peer's queue".to_owned()
            )],
            undelivered(album_state(&server).await),
            "a batch its peer never served for a day is undelivered, saying why",
        );
    }

    #[tokio::test]
    async fn queue_counts_each_failure_of_a_batch_no_file_of_which_transferred() {
        let hour_ago = slskd_time_ago(SignedDuration::from_hours(1));
        let server = MockServer::start().await;
        mount_album(
            &server,
            serde_json::json!([
                {"id": "f1", "filename": "01.flac", "state": "Completed, Rejected", "size": 100,
                 "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago},
                {"id": "f2", "filename": "02.flac", "state": "Completed, Rejected", "size": 100,
                 "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago},
                {"id": "f3", "filename": "03.flac", "state": "Completed, TimedOut", "size": 100,
                 "bytesTransferred": 0, "requestedAt": hour_ago, "endedAt": hour_ago}
            ]),
        )
        .await;
        assert_eq!(
            vec![Some(
                "no file transferred: 2 rejected by the peer, 1 timed out".to_owned()
            )],
            undelivered(album_state(&server).await),
            "the failure counts every file that failed, by why",
        );
    }

    #[tokio::test]
    async fn queue_holds_a_batch_whose_file_just_timed_out_for_its_retry() {
        let minute_ago = slskd_time_ago(SignedDuration::from_mins(1));
        let server = MockServer::start().await;
        mount_album(
            &server,
            serde_json::json!([
                {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 100,
                 "bytesTransferred": 100, "requestedAt": minute_ago, "endedAt": minute_ago},
                {"id": "f2", "filename": "02.flac", "state": "Completed, TimedOut", "size": 100,
                 "bytesTransferred": 0, "requestedAt": minute_ago, "endedAt": minute_ago}
            ]),
        )
        .await;
        assert_eq!(
            vec![QueueState::Queued],
            album_state(&server).await,
            "a file that timed out a minute ago still waits for its retry",
        );
    }

    #[tokio::test]
    async fn resume_asks_the_peer_again_for_only_the_files_that_timed_out() {
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, TimedOut"),
                    record("f3", r"Music\Album\03.flac", "Completed, Rejected"),
                ],
            ),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Album\02.flac", "size": AUDIO.len()}],
                "options": {"destination": "Album"}
            })))
            .respond_with(batch_created(&["f4"]))
            .expect(1)
            .mount(&server)
            .await;

        client_for(&server)
            .resume(&batch_handle(r"Music\Album"))
            .await
            .expect("the timed-out file is requested again");
    }

    #[tokio::test]
    async fn resume_of_a_batch_with_no_timed_out_file_requests_nothing() {
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, Rejected"),
                ],
            ),
        )
        .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;

        client_for(&server)
            .resume(&batch_handle(r"Music\Album"))
            .await
            .expect("nothing to ask for is no failure");
    }

    #[tokio::test]
    async fn resume_asks_again_for_a_timed_out_disc_file_into_its_disc_folder() {
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            two_disc_downloads("Completed, Succeeded", "Completed, TimedOut"),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Album\CD2\01.flac", "size": AUDIO.len()}],
                "options": {"destination": "Album/Disc 2"}
            })))
            .respond_with(batch_created(&["f3"]))
            .expect(1)
            .mount(&server)
            .await;
        forbid_peer_enqueue(&server).await;

        client_for(&server)
            .resume(&batch_handle(r"Music\Album"))
            .await
            .expect("the timed-out disc file is requested again");
    }

    #[tokio::test]
    async fn remove_drops_each_batch_transfer_record() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 40}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        expect_removal(&server, &["f1"]).await;
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "slsk://peer/Album".to_owned(),
        };
        let downloads = TempDir::new().expect("tempdir");
        client_with_dir(&server, Some(downloads.path().to_path_buf()))
            .remove(&handle, true)
            .await
            .expect("remove");
    }

    // slskd 0.26's application state, cut to its `version` and `server` objects.
    fn application(state: &str, connected: bool, logged_in: bool) -> serde_json::Value {
        serde_json::json!({
            "version": {"full": "0.26.2.0"},
            "server": {
                "address": "vps.slsknet.org",
                "ipEndPoint": "208.76.170.59:2271",
                "state": state,
                "isConnected": connected,
                "isConnecting": false,
                "isLoggedIn": logged_in,
                "isLoggingIn": false,
                "isTransitioning": !logged_in,
            },
        })
    }

    fn logged_in() -> serde_json::Value {
        application("Connected, LoggedIn", true, true)
    }

    async fn health_answering(body: serde_json::Value) -> Result<(), DownloadError> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        client_for(&server).health().await
    }

    #[tokio::test]
    async fn health_passes_while_slskd_is_logged_in_to_soulseek() {
        health_answering(logged_in())
            .await
            .expect("a logged-in slskd is healthy");
    }

    #[tokio::test]
    async fn health_fails_naming_the_state_while_slskd_is_off_the_soulseek_network() {
        for (state, connected) in [("Disconnecting", false), ("Connected", true)] {
            let err = health_answering(application(state, connected, false))
                .await
                .expect_err("an slskd not logged in to Soulseek is unhealthy");

            assert!(
                matches!(err, DownloadError::Offline { .. }),
                "slskd answered, so it is offline, not unreachable: {err:?}"
            );
            assert_eq!(
                format!(
                    "download client error: slskd is not logged in to the Soulseek network \
                     (its server state is {state})"
                ),
                err.to_string(),
            );
        }
    }

    #[tokio::test]
    async fn health_never_repeats_an_application_state_it_cannot_read() {
        for body in [
            serde_json::json!({"version": {"full": SLSKD_MARK}}),
            application(SLSKD_MARK, false, false),
        ] {
            let err = health_answering(body)
                .await
                .expect_err("an unreadable application state is unhealthy");

            assert!(
                err.to_string().starts_with(
                    "download client error: slskd's answer to the health check did not decode"
                ) && !err.to_string().contains(SLSKD_MARK),
                "an unreadable state is worded in cider's words: {err}"
            );
        }
    }

    #[tokio::test]
    async fn a_program_without_slskd_s_page_is_the_wrong_service() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let health = client_for(&server).health().await;
        assert!(
            matches!(&health, Err(DownloadError::Other { source }) if source.is::<WrongService>()),
            "a 404 on slskd's own page is another program's: {health:?}"
        );
    }

    #[tokio::test]
    async fn health_auth_failed_on_401() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        assert!(matches!(
            client_for(&server).health().await,
            Err(DownloadError::AuthFailed { .. })
        ));
    }

    #[tokio::test]
    async fn the_connection_reads_logged_in_disconnecting_and_every_other_state() {
        let mut read = Vec::new();
        for (state, connected, logged_in) in [
            ("Connected, LoggedIn", true, true),
            ("Disconnecting", false, false),
            ("Disconnected", false, false),
            ("Connected, LoggingIn", true, false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v0/application"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(application(state, connected, logged_in)),
                )
                .mount(&server)
                .await;
            read.push(
                client_for(&server)
                    .connection()
                    .await
                    .expect("the server state reads"),
            );
        }
        assert_eq!(
            vec![
                Connection::LoggedIn,
                Connection::Disconnecting,
                Connection::NotLoggedIn,
                Connection::NotLoggedIn,
            ],
            read,
        );
    }

    #[tokio::test]
    async fn the_connection_read_needs_no_downloads_directory() {
        let dir = TempDir::new().expect("tempdir");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(application(
                "Disconnecting",
                false,
                false,
            )))
            .mount(&server)
            .await;
        let client = client_with_dir(&server, Some(dir.path().join("does-not-exist")));

        assert!(
            matches!(
                client.health().await,
                Err(DownloadError::FolderUnread { .. })
            ),
            "the probe fails on the missing downloads directory"
        );
        assert_eq!(
            Connection::Disconnecting,
            client
                .connection()
                .await
                .expect("the server state reads without the directory"),
        );
    }

    #[tokio::test]
    async fn reconnect_puts_slskds_server_route_with_the_key_and_no_body() {
        for status in [200_u16, 205] {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path("/api/v0/server"))
                .and(header("x-api-key", "k"))
                .and(|request: &Request| {
                    request.body.is_empty() && !request.headers.contains_key("content-type")
                })
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;

            client_for(&server)
                .reconnect()
                .await
                .unwrap_or_else(|err| panic!("slskd's {status} is a reconnect: {err}"));
        }
    }

    #[tokio::test]
    async fn a_reconnect_slskd_forbids_is_an_auth_failure_in_ciders_words() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v0/server"))
            .respond_with(ResponseTemplate::new(403).set_body_string(SLSKD_MARK))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .reconnect()
            .await
            .expect_err("slskd refused the reconnect");

        assert!(
            matches!(err, DownloadError::AuthFailed { .. }),
            "a 403 is the key's refusal: {err:?}"
        );
        assert_eq!(
            "download client authentication failed: slskd answered the reconnect with a client \
             error (403 Forbidden)",
            err.to_string(),
        );
    }

    #[tokio::test]
    async fn every_slskd_call_carries_the_api_key_header() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": "Album", "files": [{"filename": "01.flac", "size": 100}]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(listing(
                r"Album",
                &[record("t1", r"Album\01.flac", "Completed, Succeeded")],
            )))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v0/server"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let client = client_for(&server);
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "slsk://peer/Album".to_owned(),
        };

        client
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("the folder is queued");
        client.health().await.expect("the probe passes");
        client.queue().await.expect("the queue reads");
        client.resume(&handle).await.expect("the resume reads");
        client
            .remove(&handle, false)
            .await
            .expect("the records are dropped");
        client.connection().await.expect("the server state reads");
        client.reconnect().await.expect("the reconnect is taken");

        let sent: Vec<String> = server
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .map(|request| {
                let key = request
                    .headers
                    .get("x-api-key")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("<none>");
                let query = request
                    .url
                    .query()
                    .map(|query| format!("?{query}"))
                    .unwrap_or_default();
                format!(
                    "{} {}{query} x-api-key: {key}",
                    request.method,
                    request.url.path()
                )
            })
            .collect();
        assert_eq!(
            vec![
                "POST /api/v0/users/peer/directory x-api-key: k",
                "POST /api/v0/transfers/downloads/batches x-api-key: k",
                "GET /api/v0/application x-api-key: k",
                "GET /api/v0/transfers/downloads x-api-key: k",
                "GET /api/v0/transfers/downloads x-api-key: k",
                "GET /api/v0/transfers/downloads x-api-key: k",
                "DELETE /api/v0/transfers/downloads/peer/t1?remove=true x-api-key: k",
                "GET /api/v0/application x-api-key: k",
                "PUT /api/v0/server x-api-key: k",
            ],
            sent
        );
    }

    #[tokio::test]
    async fn a_redirect_is_never_followed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/elsewhere"))
            .mount(&server)
            .await;
        Mock::given(path("/elsewhere"))
            .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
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
    async fn a_host_name_resolving_to_a_blocked_address_is_never_dialled() {
        let server = MockServer::start().await;
        Mock::given(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
            .expect(0)
            .mount(&server)
            .await;
        let client = SoulseekClient::create(
            DownloadClientId::new(1),
            "slskd".to_owned(),
            BaseUrl::parse(&format!("http://localhost:{}", server.address().port())).expect("url"),
            None,
            None,
            PathMappings::default(),
            EgressGuard::new(|_| Some("the address is blocked".to_owned())),
        )
        .expect("create");

        let err = client.health().await.expect_err("the guard refuses slskd");

        assert_eq!(
            Some("the address is blocked"),
            err.egress_refusal(),
            "the egress guard's refusal is the failure: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_queue_read_or_health_probe_never_repeats_slskds_answer() {
        for status in [400_u16, 500] {
            let server = MockServer::start().await;
            for route in ["/api/v0/transfers/downloads", "/api/v0/application"] {
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
                    .mount(&server)
                    .await;
            }
            Mock::given(method("PUT"))
                .and(path("/api/v0/server"))
                .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
                .mount(&server)
                .await;
            let client = client_for(&server);

            let queue = client.queue().await.expect_err("slskd refused the listing");
            let health = client.health().await.expect_err("slskd refused the probe");
            let reconnect = client
                .reconnect()
                .await
                .expect_err("slskd refused the reconnect");

            assert!(
                [&queue, &health, &reconnect]
                    .iter()
                    .all(|err| !err.to_string().contains(SLSKD_MARK)),
                "a {status} from slskd is worded in cider's words, never slskd's text: \
                 queue `{queue}`, health `{health}`, reconnect `{reconnect}`"
            );
        }
    }

    #[tokio::test]
    async fn a_queue_listing_that_does_not_decode_never_repeats_its_text() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [{"directory": "Album", "files": [
                    {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Succeeded",
                     "size": SLSKD_MARK, "bytesTransferred": 1}
                ]}]}
            ])))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .queue()
            .await
            .expect_err("a listing of the wrong shape fails the read");

        assert!(
            !err.to_string().contains(SLSKD_MARK),
            "an undecodable listing is worded in cider's words, never the text it carried: {err}"
        );
    }

    #[tokio::test]
    async fn health_passes_when_the_downloads_dir_is_readable() {
        let dir = TempDir::new().expect("tempdir");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(logged_in()))
            .mount(&server)
            .await;
        client_with_dir(&server, Some(dir.path().to_path_buf()))
            .health()
            .await
            .expect("readable downloads dir + reachable slskd is healthy");
    }

    #[tokio::test]
    async fn health_fails_before_the_network_when_the_downloads_dir_is_missing() {
        let dir = TempDir::new().expect("tempdir");
        let missing = dir.path().join("does-not-exist");
        // No slskd mock is mounted: the readability check must fail first, so the
        // probe never reaches the network.
        let server = MockServer::start().await;
        assert!(matches!(
            client_with_dir(&server, Some(missing)).health().await,
            Err(DownloadError::FolderUnread { .. })
        ));
    }

    #[test]
    fn external_id_is_unambiguous_across_the_peer_dir_split() {
        // A `/` in the peer must not let peer `a/b`+dir `c` collide with peer
        // `a`+dir `b/c` -- a collision would let remove() purge a different batch.
        assert_ne!(batch_external_id("a/b", "c"), batch_external_id("a", "b/c"));
        assert_eq!(
            Some(("a/b".to_owned(), "c".to_owned())),
            split_external_id(&batch_external_id("a/b", "c"))
        );
    }

    #[tokio::test]
    async fn enqueue_percent_encodes_a_malicious_peer_in_the_path() {
        // A username carrying URL metacharacters must hit the ENCODED directory
        // endpoint, never split the path or redirect the request.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/ev%2Fil%3Fx%23y/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": "01.flac", "size": 100}]
                }])),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({"username": "ev/il?x#y"}),
            ))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;
        client_for(&server)
            .enqueue(peer_folder("ev/il?x#y", "Album", Some(1)))
            .await
            .expect("enqueue");
    }

    #[test]
    fn external_id_normalizes_a_trailing_separator() {
        assert_eq!(
            batch_external_id("p", "Album"),
            batch_external_id("p", "Album/")
        );
        assert_eq!(
            batch_external_id("p", "Album"),
            batch_external_id("p", r"Album\")
        );
    }

    // A stored handle must keep matching its live batch, byte for byte.
    #[test]
    fn a_batch_handle_spells_its_peer_and_folder_as_stored_grabs_do() {
        let handles: Vec<String> = [
            ("Peer", "Album"),
            ("MixedCase", "Album/"),
            ("a/b", r"Music\Album\"),
            ("ev/il?x#y", r"Music\.."),
            ("Ünï", "a.b"),
            ("Peer", "Déjà Vu"),
            ("Peer", ".."),
        ]
        .into_iter()
        .map(|(peer, dir)| batch_external_id(peer, dir))
        .collect();
        assert_eq!(
            vec![
                "slsk://Peer/Album",
                "slsk://MixedCase/Album",
                "slsk://a%2Fb/Music%5CAlbum",
                "slsk://ev%2Fil%3Fx%23y/Music%5C%2E%2E",
                "slsk://%C3%9Cn%C3%AF/a%2Eb",
                "slsk://Peer/D%C3%A9j%C3%A0%20Vu",
                "slsk://Peer/%2E%2E",
            ],
            handles,
        );
    }

    #[tokio::test]
    async fn queue_parses_a_floating_point_average_speed() {
        // slskd reports averageSpeed as a computed float (bytes/sec); a u64 field
        // rejected it with "invalid type: floating point, expected u64", failing
        // the whole queue snapshot once the queue polls the soulseek client.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Music\\Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 50, "averageSpeed": 792_871.855_444_669_3_f64}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        let items = client_full(
            &server,
            Some(PathBuf::from("/downloads")),
            PathMappings::default(),
        )
        .queue()
        .await
        .expect("queue must parse a float averageSpeed");
        assert_eq!(1, items.len());
        assert_eq!(792_872, items[0].speed_bytes_per_sec);
    }

    #[tokio::test]
    async fn queue_reconstructs_content_path_across_a_path_mapping() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Music\\Great Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        // slskd reports the downloads dir as /downloads (container); the host sees
        // it at /mnt/host/dl, and the folder name is the last path component.
        let mappings =
            PathMappings::from_pairs([("/downloads".to_owned(), "/mnt/host/dl".to_owned())]);
        let items = client_full(&server, Some(PathBuf::from("/downloads")), mappings)
            .queue()
            .await
            .expect("queue");
        assert_eq!(1, items.len());
        assert_eq!(
            PathBuf::from("/mnt/host/dl/Great Album"),
            items[0].content_path
        );
        assert_eq!(PathBuf::from("/mnt/host/dl"), items[0].save_path);
    }

    #[tokio::test]
    async fn queue_sanitises_a_traversal_folder_name_into_the_content_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Music\\..", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue");
        assert_eq!(1, items.len());
        // The `..` folder name is neutralised so it cannot escape the downloads dir.
        assert_eq!(PathBuf::from("/downloads/-"), items[0].content_path);
    }

    #[tokio::test]
    async fn queue_omits_a_folder_when_no_downloads_dir_is_configured() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        // A client with no configured downloads dir cannot reconstruct a path, so
        // the folder is omitted rather than emitted with a bare, unimportable name.
        let items = client_for(&server).queue().await.expect("queue");
        assert!(items.is_empty());
    }

    #[tokio::test]
    async fn queue_reads_a_disc_split_album_as_one_batch_in_its_album_folder() {
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            two_disc_downloads("Completed, Succeeded", "Completed, Succeeded"),
        )
        .await;

        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue");

        let album_bytes =
            u64::try_from(2 * AUDIO.len()).expect("the two fixture files' bytes fit a u64");
        assert_eq!(
            vec![QueueItem {
                handle: batch_handle(r"Music\Album"),
                name: "Album".to_owned(),
                client: "slskd".to_owned(),
                category: String::new(),
                progress: 1.0,
                state: QueueState::Completed,
                size_bytes: album_bytes,
                downloaded_bytes: album_bytes,
                speed_bytes_per_sec: 0,
                eta: None,
                save_path: PathBuf::from("/downloads"),
                content_path: PathBuf::from("/downloads/Album"),
            }],
            items,
            "both discs read as one batch, keyed and placed by the album folder",
        );
    }

    #[tokio::test]
    async fn queue_maps_an_empty_batch_as_non_terminal_not_completed() {
        // A directory node with an absent/empty files array must NOT read Completed
        // (0/0 bytes) -- that would fire the import on nothing.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [{"directory": "Album"}]}
            ])))
            .mount(&server)
            .await;
        let items = client_with_dir(&server, Some(PathBuf::from("/downloads")))
            .queue()
            .await
            .expect("queue");
        assert_eq!(1, items.len());
        assert_eq!(QueueState::Queued, items[0].state);
    }

    #[tokio::test]
    async fn remove_attempts_every_delete_and_errors_when_one_fails() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "peer", "directories": [
                    {"directory": "Album", "files": [
                        {"id": "f1", "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10},
                        {"id": "f2", "filename": "02.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        // f1's delete fails, f2's succeeds -- BOTH must be attempted (no leak), and
        // remove must surface an error.
        Mock::given(method("DELETE"))
            .and(path("/api/v0/transfers/downloads/peer/f1"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v0/transfers/downloads/peer/f2"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "slsk://peer/Album".to_owned(),
        };
        assert!(matches!(
            client_for(&server).remove(&handle, false).await,
            Err(DownloadError::Rejected { .. })
        ));
    }

    #[tokio::test]
    async fn a_transfer_delete_encodes_the_peer_and_id_as_one_segment_each() {
        const TRANSFER: &str = "0f8a2b1c-3d4e-4f50-8a6b-7c8d9e0f1a2b";
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": "a b/c", "directories": [
                    {"directory": "Album", "files": [
                        {"id": TRANSFER, "filename": "01.flac", "state": "InProgress", "size": 100, "bytesTransferred": 10}
                    ]}
                ]}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(format!(
                "/api/v0/transfers/downloads/a%20b%2Fc/{TRANSFER}"
            )))
            .and(query_param("remove", "true"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let handle = DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: "slsk://a%20b%2Fc/Album".to_owned(),
        };
        client_for(&server)
            .remove(&handle, false)
            .await
            .expect("the transfer delete reaches slskd");
    }

    #[tokio::test]
    async fn remove_reports_each_transfer_delete_failure_in_cider_s_words() {
        const LAST: &str =
            "download client rejected request: 1 of 1 Soulseek transfer delete(s) failed; last:";
        for (status, expected) in [
            (
                400,
                format!(
                    "{LAST} download client rejected request: slskd answered the transfer delete \
                     with a client error (400 Bad Request)"
                ),
            ),
            (
                401,
                format!(
                    "{LAST} download client authentication failed: slskd answered the transfer \
                     delete with a client error (401 Unauthorized)"
                ),
            ),
            (
                404,
                format!(
                    "{LAST} download client rejected request: slskd answered the transfer delete \
                     with a client error (404 Not Found)"
                ),
            ),
            (
                500,
                format!(
                    "{LAST} download client unreachable: upstream 500 Internal Server Error: slskd \
                     answered the transfer delete with a server error (500 Internal Server Error)"
                ),
            ),
            (
                302,
                format!(
                    "{LAST} download client unreachable: upstream 302 Found: slskd answered the \
                     transfer delete with an unexpected status (302 Found)"
                ),
            ),
        ] {
            let server = MockServer::start().await;
            mount_batch(
                &server,
                listing(
                    "Album",
                    &[record("f1", r"Album\01.flac", "Completed, Succeeded")],
                ),
            )
            .await;
            Mock::given(method("DELETE"))
                .and(path("/api/v0/transfers/downloads/peer/f1"))
                .respond_with(ResponseTemplate::new(status).set_body_string(SLSKD_MARK))
                .mount(&server)
                .await;

            let err = client_for(&server)
                .remove(&batch_handle("Album"), false)
                .await
                .expect_err("a delete slskd refused fails the removal");
            assert_eq!(
                expected,
                err.to_string(),
                "{status}: the delete's failure in cider's words, never slskd's answer",
            );
        }
    }

    #[tokio::test]
    async fn remove_with_delete_files_deletes_the_batch_files_and_the_emptied_folder() {
        // slskd's transfer delete drops only the record; the bytes are cider's to
        // delete, through the same container->host mapping `queue()` reads.
        let tmp = TempDir::new().expect("tempdir");
        let host_root = tmp.path().join("dl");
        write_files(&host_root.join("Album"), &["01.flac", "02.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
                ],
            ),
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;
        let mappings = PathMappings::from_pairs([(
            "/downloads".to_owned(),
            host_root.to_str().expect("utf-8 tempdir").to_owned(),
        )]);

        client_full(&server, Some(PathBuf::from("/downloads")), mappings)
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's records and files are deleted");

        assert!(
            !host_root.join("Album").exists(),
            "the batch's files are deleted and the emptied folder with them",
        );
        assert!(
            host_root.is_dir(),
            "the downloads dir itself is never removed"
        );
    }

    #[tokio::test]
    async fn remove_with_delete_files_deletes_every_disc_folder_and_the_album_folder() {
        let tmp = TempDir::new().expect("tempdir");
        let host_root = tmp.path().join("dl");
        write_files(&host_root.join("Album").join("Disc 1"), &["01.flac"]);
        write_files(&host_root.join("Album").join("Disc 2"), &["01.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            two_disc_downloads("Completed, Succeeded", "Completed, Succeeded"),
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;
        let mappings = PathMappings::from_pairs([(
            "/downloads".to_owned(),
            host_root.to_str().expect("utf-8 tempdir").to_owned(),
        )]);

        client_full(&server, Some(PathBuf::from("/downloads")), mappings)
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("both discs' records and files are deleted");

        assert!(
            !host_root.join("Album").exists(),
            "each emptied disc folder goes, then the album folder",
        );
        assert!(host_root.is_dir(), "the downloads dir itself stays");
    }

    #[tokio::test]
    async fn remove_keeps_a_foreign_file_and_the_folder_it_still_occupies() {
        // Two grabs whose remote folders sanitise to the same name share one local
        // folder: only this batch's own file goes.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac", "03.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("remove");

        assert!(
            !album.join("01.flac").exists(),
            "the batch's file is deleted"
        );
        assert!(
            album.join("03.flac").exists(),
            "a file no transfer record of this batch names is left alone",
        );
        assert!(album.is_dir(), "a folder that still holds a file stays");
    }

    #[tokio::test]
    async fn remove_with_delete_files_deletes_the_renamed_copy_its_transfer_wrote_and_keeps_the_plain_name()
     {
        // The plain 01.flac is another batch's: f1 collided with it, and slskd's
        // completion event names the renamed copy f1 actually wrote.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac", "01_639198796559168130.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        mount_events(
            &server,
            &[completion(
                "f1",
                "/downloads/Album/01_639198796559168130.flac",
            )],
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's file is deleted");

        assert!(
            !album.join("01_639198796559168130.flac").exists(),
            "the renamed copy the batch's transfer wrote is deleted",
        );
        assert!(
            album.join("01.flac").exists(),
            "the plain name no event of the batch names is left",
        );
    }

    #[tokio::test]
    async fn remove_leaves_a_file_a_newer_transfer_of_another_batch_completed_at_the_same_path() {
        // f1 wrote 01.flac; once that was gone another peer's o1 wrote the same
        // path, so the file there now is o1's.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        mount_events(
            &server,
            &[
                completion("o1", "/downloads/Album/01.flac"),
                completion("f1", "/downloads/Album/01.flac"),
            ],
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a file left for another transfer is not a failure");

        assert!(
            album.join("01.flac").exists(),
            "a path another transfer completed after the batch's is that transfer's file",
        );
    }

    #[tokio::test]
    async fn remove_deletes_a_path_a_newer_record_of_the_same_batch_completed() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\01.flac", "Completed, Succeeded"),
                ],
            ),
        )
        .await;
        mount_events(
            &server,
            &[
                completion("f2", "/downloads/Album/01.flac"),
                completion("f1", "/downloads/Album/01.flac"),
            ],
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's newer record deletes the file");

        assert!(
            !album.exists(),
            "a path the batch's own newer record completed is the batch's file",
        );
    }

    #[tokio::test]
    async fn remove_matches_a_completion_to_its_record_whatever_the_id_case() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        mount_events(&server, &[completion("F1", "/downloads/Album/01.flac")]).await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's file is deleted");

        assert!(!album.exists(), "the completion names the record's file");
    }

    #[tokio::test]
    async fn remove_leaves_the_file_of_a_record_no_completion_names() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        mount_events(&server, &[completion("o1", "/downloads/Album/02.flac")]).await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a file left with no completion is not a failure");

        assert!(
            album.join("01.flac").exists(),
            "with no completion of its record the batch cannot name its file",
        );
    }

    #[tokio::test]
    async fn remove_leaves_a_file_its_completion_places_outside_the_record_folder() {
        // The record lands in `Album/Disc 1`; a completion naming `Album` itself
        // does not place the file there.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        write_files(&album.join("Disc 1"), &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album\CD1",
                &[record(
                    "f1",
                    r"Music\Album\CD1\01.flac",
                    "Completed, Succeeded",
                )],
            ),
        )
        .await;
        mount_events(&server, &[completion("f1", "/downloads/Album/01.flac")]).await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a file left with no completion in its folder is not a failure");

        assert!(
            album.join("01.flac").exists() && album.join("Disc 1/01.flac").exists(),
            "a completion outside the record's folder names no file of it",
        );
    }

    #[tokio::test]
    async fn remove_keeps_the_records_and_every_file_when_the_events_cannot_be_read() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/events"))
            .respond_with(ResponseTemplate::new(500).set_body_string(SLSKD_MARK))
            .mount(&server)
            .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let err = client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect_err("an unread event listing fails the removal");

        assert_eq!(
            "download client rejected request: slskd's completion events could not be read to \
             name the batch's files: download client unreachable: upstream 500 Internal Server \
             Error: slskd answered the event listing with a server error (500 Internal Server \
             Error); kept the batch's transfer records so a retry can find its files",
            err.to_string(),
        );
        assert!(album.join("01.flac").exists(), "no file is deleted");
        server.verify().await;
    }

    #[tokio::test]
    async fn remove_reads_the_next_event_page_while_it_is_not_past_the_batch_end() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[ended_record("f1", "2026-11-21T10:00:00Z")],
            ),
        )
        .await;
        mount_event_page(&server, "0", full_page("2026-11-21T11:00:00")).await;
        mount_event_page(
            &server,
            "1000",
            vec![timed(
                completion("f1", "/downloads/Album/01.flac"),
                "2026-11-21T10:00:00",
            )],
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's file is deleted");

        assert!(!album.exists(), "the completion on the second page is read");
    }

    #[tokio::test]
    async fn remove_reads_no_event_page_past_the_batch_end() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[ended_record("f1", "2026-11-21T10:00:00Z")],
            ),
        )
        .await;
        let mut page = full_page("2026-11-21T11:00:00");
        page[998] = timed(
            completion("f1", "/downloads/Album/01.flac"),
            "2026-11-21T10:00:00",
        );
        if let Some(oldest) = page.last_mut() {
            *oldest = timed(oldest.clone(), "2026-11-21T09:00:00");
        }
        mount_event_page(&server, "0", page).await;
        Mock::given(method("GET"))
            .and(path("/api/v0/events"))
            .and(query_param("offset", "1000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
            .expect(0)
            .mount(&server)
            .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the batch's file is deleted");

        assert!(!album.exists(), "the batch's file is deleted");
        server.verify().await;
    }

    #[tokio::test]
    async fn remove_keeps_the_records_and_every_file_when_a_completion_does_not_decode() {
        // The completion that does not decode could be a later transfer's at the
        // batch's path, so nothing is deleted on a listing read only in part.
        for data in ["not json", r#"{"transfer": {"id": "o1"}}"#] {
            let tmp = TempDir::new().expect("tempdir");
            let album = tmp.path().join("Album");
            write_files(&album, &["01.flac"]);
            let server = MockServer::start().await;
            mount_downloads(
                &server,
                listing(
                    r"Music\Album",
                    &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
                ),
            )
            .await;
            let mut undecodable = completion("o1", "/downloads/Album/01.flac");
            undecodable["data"] = Value::from(data);
            mount_events(
                &server,
                &[undecodable, completion("f1", "/downloads/Album/01.flac")],
            )
            .await;
            expect_cancels_keeping_records(&server, &["f1"]).await;

            let err = client_with_dir(&server, Some(tmp.path().to_path_buf()))
                .remove(&batch_handle(r"Music\Album"), true)
                .await
                .expect_err("a completion that does not decode fails the removal");

            let reason = err.to_string();
            assert!(
                reason.contains(
                    "slskd's completion events could not be read to name the batch's files: \
                     download client error: slskd's answer to the event listing did not decode"
                ) && reason
                    .ends_with("kept the batch's transfer records so a retry can find its files"),
                "{data}: the error names the undecodable event listing and the kept records: \
                 {reason}",
            );
            assert!(album.join("01.flac").exists(), "{data}: no file is deleted");
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn remove_reads_every_event_page_while_a_record_end_does_not_read() {
        // f2's end does not read, so f1's end bounds nothing: f2's completion
        // lies on a page past it.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac", "02.flac"]);
        let server = MockServer::start().await;
        let mut unread_end = record("f2", r"Music\Album\02.flac", "Completed, Succeeded");
        unread_end["endedAt"] = Value::from("not a time");
        mount_downloads(
            &server,
            listing(
                r"Music\Album",
                &[ended_record("f1", "2026-11-21T10:00:00Z"), unread_end],
            ),
        )
        .await;
        let mut page = full_page("2026-11-21T11:00:00");
        page[998] = timed(
            completion("f1", "/downloads/Album/01.flac"),
            "2026-11-21T10:00:00",
        );
        if let Some(oldest) = page.last_mut() {
            *oldest = timed(oldest.clone(), "2026-11-21T09:00:00");
        }
        mount_event_page(&server, "0", page).await;
        mount_event_page(
            &server,
            "1000",
            vec![timed(
                completion("f2", "/downloads/Album/02.flac"),
                "2026-11-21T08:00:00",
            )],
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("both of the batch's files are deleted");

        assert!(
            !album.exists(),
            "the completion past the other record's end is read and its file deleted",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn remove_keeps_a_same_named_file_whose_size_differs_from_the_record() {
        // A file at the path the batch's completion names, but of another size,
        // cannot be proven the batch's: a path alone would delete it.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        let other_encode: &[u8] = b"the other grab's encode";
        std::fs::create_dir_all(&album).expect("create the album folder");
        std::fs::write(album.join("01.flac"), other_encode).expect("write the other encode");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a file left for its size is not a failure");

        assert_eq!(
            other_encode.to_vec(),
            std::fs::read(album.join("01.flac")).expect("the other encode survives"),
            "a name match alone never deletes a file of another size",
        );
    }

    #[tokio::test]
    async fn remove_leaves_a_name_the_batch_never_completed() {
        // slskd moves a file into the downloads folder only once its transfer
        // succeeded; this batch's 02.flac errored, so the 02.flac on disk is some
        // other grab's and is not this batch's to delete.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac", "02.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, Errored"),
                ],
            ),
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("remove");

        assert!(
            !album.join("01.flac").exists(),
            "the completed file is deleted"
        );
        assert!(
            album.join("02.flac").exists(),
            "an errored transfer never landed a file, so its name is not deleted",
        );
    }

    #[tokio::test]
    async fn remove_without_delete_files_drops_the_records_and_keeps_every_file() {
        // `remove=true` is slskd's record drop, not a file purge, so it is sent on
        // both paths; delete_files=false only keeps cider off the disk.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_record_drops(&server, &["f1"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), false)
            .await
            .expect("the record is dropped");

        assert!(
            album.join("01.flac").exists(),
            "delete_files=false touches no file"
        );
    }

    #[tokio::test]
    async fn remove_confines_a_hostile_peer_folder_name_to_the_downloads_dir() {
        // Folder and file names are peer-authored. A traversal, absolute, or
        // backslash-laden name resolves through the same sanitising reconstruction
        // `queue()` uses, so its delete lands inside the downloads dir and never on
        // the file the raw name points at.
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("downloads");
        let absolute = tmp.path().join("outside");
        let absolute_dir = absolute.to_str().expect("utf-8 tempdir").to_owned();
        write_files(tmp.path(), &["01.flac"]);
        write_files(&absolute, &["02.flac"]);
        write_files(&tmp.path().join("evil"), &["03.flac"]);
        write_files(&root.join("-"), &["01.flac"]);
        write_files(&root.join("outside"), &["02.flac"]);
        write_files(&root.join("evil"), &["03.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            serde_json::json!([{"username": "peer", "directories": [
                {"directory": "..", "files": [record("a1", r"..\01.flac", "Completed, Succeeded")]},
                {"directory": absolute_dir, "files": [
                    record("b1", &format!("{absolute_dir}/02.flac"), "Completed, Succeeded")
                ]},
                {"directory": r"..\..\evil", "files": [
                    record("c1", r"..\..\evil\03.flac", "Completed, Succeeded")
                ]}
            ]}]),
        )
        .await;
        expect_removal(&server, &["a1", "b1", "c1"]).await;
        let client = client_with_dir(&server, Some(root.clone()));

        for remote_dir in ["..", absolute_dir.as_str(), r"..\..\evil"] {
            client
                .remove(&batch_handle(remote_dir), true)
                .await
                .expect("a hostile batch removes cleanly inside the root");
        }

        assert!(
            tmp.path().join("01.flac").exists(),
            "`..` cannot climb out of the downloads dir",
        );
        assert!(
            absolute.join("02.flac").exists(),
            "an absolute folder name is not joined as an absolute path",
        );
        assert!(
            tmp.path().join("evil/03.flac").exists(),
            "a backslash traversal cannot climb out of the downloads dir",
        );
        for confined in ["-", "outside", "evil"] {
            assert!(
                !root.join(confined).exists(),
                "the delete landed on the sanitised folder `{confined}` inside the root",
            );
        }
    }

    #[tokio::test]
    async fn remove_cancels_every_transfer_even_when_the_disk_pass_is_refused() {
        // The records stay for a retry when the disk pass fails, so the cancel
        // cannot ride on the record drop: an in-flight transfer must still stop.
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("downloads");
        let outside = tmp.path().join("elsewhere");
        write_files(&root, &[]);
        write_files(&outside, &["01.flac"]);
        std::os::unix::fs::symlink(&outside, root.join("Album")).expect("symlink the folder");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "InProgress"),
                ],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1", "f2"]).await;

        let result = client_with_dir(&server, Some(root))
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        assert!(
            matches!(result, Err(DownloadError::Rejected { .. })),
            "a refused disk pass fails the removal: {result:?}",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn remove_refuses_a_symlinked_album_folder_leading_out_of_the_downloads_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("downloads");
        let outside = tmp.path().join("elsewhere");
        write_files(&root, &[]);
        write_files(&outside, &["01.flac"]);
        std::os::unix::fs::symlink(&outside, root.join("Album")).expect("symlink the folder");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_with_dir(&server, Some(root.clone()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("a refused folder must surface as an error, got {result:?}");
        };
        assert!(
            reason.contains("Album") && reason.contains("symlink"),
            "the error names the refused folder and why: {reason}",
        );
        assert!(
            outside.join("01.flac").exists(),
            "a symlinked folder is never descended into",
        );
        assert!(
            std::fs::symlink_metadata(root.join("Album"))
                .expect("the link survives")
                .file_type()
                .is_symlink(),
            "the folder link itself is left in place",
        );
    }

    #[tokio::test]
    async fn remove_refuses_a_batch_folder_mapped_outside_the_downloads_dir() {
        // A path mapping more specific than the downloads dir's own can send the
        // batch folder elsewhere; containment is checked on the resolved folder,
        // not assumed from the join.
        let tmp = TempDir::new().expect("tempdir");
        let host_root = tmp.path().join("dl");
        let elsewhere = tmp.path().join("elsewhere");
        write_files(&host_root, &[]);
        write_files(&elsewhere, &["01.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;
        let mappings = PathMappings::from_pairs([
            (
                "/downloads".to_owned(),
                host_root.to_str().expect("utf-8 tempdir").to_owned(),
            ),
            (
                "/downloads/Album".to_owned(),
                elsewhere.to_str().expect("utf-8 tempdir").to_owned(),
            ),
        ]);

        let result = client_full(&server, Some(PathBuf::from("/downloads")), mappings)
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("an unconfined folder must surface as an error, got {result:?}");
        };
        assert!(
            reason.contains("outside the downloads directory"),
            "the error says why the folder was refused: {reason}",
        );
        assert!(
            elsewhere.join("01.flac").exists(),
            "nothing outside is deleted"
        );
    }

    #[tokio::test]
    async fn remove_fails_when_the_downloads_dir_cannot_be_resolved() {
        // A vanished downloads mount cannot prove any path is inside it, so the
        // batch's files are reported as not deleted rather than silently skipped.
        let tmp = TempDir::new().expect("tempdir");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_with_dir(&server, Some(tmp.path().join("unmounted")))
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("an unresolvable downloads dir must surface as an error, got {result:?}");
        };
        assert!(
            reason.contains("downloads directory") && reason.contains("unmounted"),
            "the error names the unresolvable downloads dir: {reason}",
        );
    }

    #[tokio::test]
    async fn remove_refuses_a_regular_file_where_the_batch_folder_should_be() {
        let tmp = TempDir::new().expect("tempdir");
        std::fs::write(tmp.path().join("Album"), AUDIO).expect("a file named like the folder");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("a file where the batch folder should be must surface, got {result:?}");
        };
        assert!(
            reason.contains("is not a directory"),
            "the error says why the folder was refused: {reason}",
        );
        assert!(
            tmp.path().join("Album").is_file(),
            "the file standing in for the folder is left alone",
        );
    }

    #[tokio::test]
    async fn remove_refuses_a_directory_under_a_batch_file_name() {
        let tmp = TempDir::new().expect("tempdir");
        let squatter = tmp.path().join("Album/01.flac");
        write_files(&squatter, &["inside.txt"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("a directory where a batch file should be must surface, got {result:?}");
        };
        assert!(
            reason.contains("is a directory")
                && reason.contains("1 of 1 Soulseek file delete(s) failed")
                && reason.contains(
                    "kept the batch's transfer records so a retry can find the files left"
                ),
            "the error says why, counts file deletes alone, and keeps the records: {reason}",
        );
        assert!(
            squatter.join("inside.txt").exists(),
            "a directory is never descended into or removed",
        );
    }

    #[tokio::test]
    async fn remove_reports_a_hostile_folder_name_escaped() {
        // A peer-authored folder name reaches the returned error, which callers
        // log: a right-to-left override or a control character in it arrives
        // escaped, never raw.
        let tmp = TempDir::new().expect("tempdir");
        let hostile = "Evil\u{202e}\u{1b}[2KAlbum";
        write_files(&tmp.path().join(hostile).join("01.flac"), &["squatter.txt"]);
        let server = MockServer::start().await;
        let remote_dir = format!(r"Music\{hostile}");
        mount_batch(
            &server,
            listing(
                &remote_dir,
                &[record(
                    "f1",
                    &format!(r"{remote_dir}\01.flac"),
                    "Completed, Succeeded",
                )],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(&remote_dir), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("a directory where a batch file should be must surface, got {result:?}");
        };
        assert!(
            reason.contains(r"Evil\u{202e}\u{1b}[2KAlbum"),
            "the folder name arrives escaped: {reason:?}",
        );
        assert!(
            !reason.contains(['\u{202e}', '\u{1b}']),
            "no raw override or control character reaches the error: {reason:?}",
        );
    }

    #[tokio::test]
    async fn remove_keeps_the_records_when_a_file_delete_fails_and_a_retry_clears_everything() {
        // The records are cider's only list of the batch's files, so they are
        // dropped only once the disk work is done: a failed delete keeps them, and
        // the retry that finds them finishes the job.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["02.flac"]);
        write_files(&album.join("01.flac"), &["squatter.txt"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
                ],
            ),
        )
        .await;
        expect_transfer_deletes(&server, &["f1", "f2"], "false", 2).await;
        expect_transfer_deletes(&server, &["f1", "f2"], "true", 1).await;
        let client = client_with_dir(&server, Some(tmp.path().to_path_buf()));

        let failed = client.remove(&batch_handle(r"Music\Album"), true).await;

        assert!(
            matches!(failed, Err(DownloadError::Rejected { .. })),
            "a failed file delete fails the removal: {failed:?}",
        );
        assert!(
            !album.join("02.flac").exists(),
            "every other file is still deleted"
        );
        let dropped = server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .filter(|request| request.url.query() == Some("remove=true"))
            .count();
        assert_eq!(
            0, dropped,
            "no record is dropped while a batch file is left undeleted"
        );

        std::fs::remove_dir_all(album.join("01.flac")).expect("clear the squatter");
        std::fs::write(album.join("01.flac"), AUDIO).expect("the real file lands");
        client
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("the retry finds the kept records and finishes");

        assert!(
            !album.exists(),
            "the retry deletes what was left and the emptied folder",
        );
    }

    #[tokio::test]
    async fn remove_with_delete_files_but_no_downloads_dir_fails_and_keeps_the_records() {
        // A legacy row with no downloads directory cannot locate the batch's files,
        // so a removal asked to delete them must not report success for deleting
        // none.
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_cancels_keeping_records(&server, &["f1"]).await;

        let result = client_for(&server)
            .remove(&batch_handle(r"Music\Album"), true)
            .await;

        let Err(DownloadError::Rejected { reason }) = result else {
            panic!("deleting files with no downloads dir must fail, got {result:?}");
        };
        assert!(
            reason.contains("no configured downloads directory")
                && reason.contains("its transfer records were kept")
                && !reason.contains("retry"),
            "the error says why, and promises no retry could find the files: {reason}",
        );
    }

    #[tokio::test]
    async fn remove_of_a_batch_with_no_records_on_a_client_without_a_downloads_dir_succeeds() {
        // With no records there is nothing to locate, so the missing downloads dir
        // is no reason to fail.
        let server = MockServer::start().await;
        mount_batch(&server, serde_json::json!([])).await;

        client_for(&server)
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a batch with no records has nothing to delete");
    }

    #[test]
    fn a_folder_left_behind_is_worded_as_the_only_thing_left() {
        // Only the folder stayed: every file went or was left on purpose, and the
        // kept records are good for removing that folder, nothing more.
        let failure = DiskReport {
            files: vec![FileOutcome::Gone],
            prune_failures: vec!["`/downloads/Album`: Device or resource busy".to_owned()],
        }
        .into_result()
        .expect_err("a folder that stayed is a failure");

        assert_eq!(
            "every batch file is deleted or deliberately left, but 1 batch folder(s) could not be removed; last: `/downloads/Album`: Device or resource busy",
            failure.describe(),
        );
        assert_eq!(
            "kept the batch's transfer records so a retry can remove the folder",
            failure.records_kept(),
        );
    }

    #[tokio::test]
    async fn remove_unlinks_a_symlinked_batch_file_without_following_it() {
        // The size rule is for regular files: a link holds none of the batch's
        // bytes, and measuring its target would mean following it. So the link
        // goes whatever its target's size — here deliberately not the record's —
        // and the target is never touched.
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("downloads");
        let outside = tmp.path().join("elsewhere");
        write_files(&root.join("Album"), &[]);
        std::fs::create_dir_all(&outside).expect("create the outside dir");
        std::fs::write(outside.join("secret.flac"), b"not the recorded size")
            .expect("write the link target");
        std::os::unix::fs::symlink(outside.join("secret.flac"), root.join("Album/01.flac"))
            .expect("symlink the file");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(root.clone()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("remove");

        assert!(
            !root.join("Album").exists(),
            "the batch's link is unlinked and its emptied folder removed",
        );
        assert_eq!(
            b"not the recorded size".to_vec(),
            std::fs::read(outside.join("secret.flac")).expect("the link's target survives"),
            "the link's target is never followed",
        );
    }

    #[tokio::test]
    async fn remove_deletes_inside_a_downloads_dir_reached_through_a_symlink() {
        // The downloads dir is compared canonically, so a symlinked downloads dir
        // is legitimate; only a symlinked album folder is refused.
        let tmp = TempDir::new().expect("tempdir");
        let real = tmp.path().join("real");
        write_files(&real.join("Album"), &["01.flac"]);
        let link = tmp.path().join("downloads");
        std::os::unix::fs::symlink(&real, &link).expect("symlink the downloads dir");
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[record("f1", r"Music\Album\01.flac", "Completed, Succeeded")],
            ),
        )
        .await;
        expect_removal(&server, &["f1"]).await;

        client_with_dir(&server, Some(link))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("remove");

        assert!(
            !real.join("Album").exists(),
            "the batch folder behind the symlinked downloads dir is cleaned",
        );
    }

    #[tokio::test]
    async fn remove_with_the_records_gone_deletes_nothing() {
        // With no transfer records there is no file list; guessing from the folder
        // name alone could delete another grab's files, so nothing is touched.
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_batch(&server, serde_json::json!([])).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("nothing left to delete is not an error");

        assert!(album.join("01.flac").exists(), "no record, no delete");
    }

    #[tokio::test]
    async fn remove_treats_an_already_missing_file_as_deleted() {
        let tmp = TempDir::new().expect("tempdir");
        let album = tmp.path().join("Album");
        write_files(&album, &["01.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Album",
                &[
                    record("f1", r"Music\Album\01.flac", "Completed, Succeeded"),
                    record("f2", r"Music\Album\02.flac", "Completed, Succeeded"),
                ],
            ),
        )
        .await;
        expect_removal(&server, &["f1", "f2"]).await;

        client_with_dir(&server, Some(tmp.path().to_path_buf()))
            .remove(&batch_handle(r"Music\Album"), true)
            .await
            .expect("a file already gone is not a failure");

        assert!(
            !album.exists(),
            "the present file is deleted and the emptied folder removed",
        );
    }

    #[tokio::test]
    async fn enqueue_parses_the_live_array_shape_and_enqueues_full_remote_paths() {
        // The verbatim slskd 0.25.1 directory-listing shape: an ARRAY of
        // directory entries whose `files[*].filename` is RELATIVE to the entry's
        // full `name`.
        let remote_dir = r"@@wmdov\-   N E W   -\Brock Berrigan - Welcome Back";
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "name": remote_dir,
                    "fileCount": 2,
                    "files": [
                        {"attributeCount": 0, "attributes": [], "code": 1, "extension": "",
                         "filename": "01 - Brock Berrigan - Welcome Back.flac", "size": 1_521_945},
                        {"attributeCount": 0, "attributes": [], "code": 1, "extension": "",
                         "filename": "cover.jpg", "size": 5}
                    ]
                }
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;
        client_for(&server)
            .enqueue(peer_folder("peer", remote_dir, Some(1)))
            .await
            .expect("the live array shape must parse and the one audio file must enqueue");
        // The audio file reached enqueue with its FULL remote path (the entry's
        // name joined to the relative filename by a backslash), not the bare
        // relative name slskd returned.
        let requests = server.received_requests().await.expect("recorded requests");
        let enqueue = requests
            .iter()
            .find(|r| r.url.path() == BATCHES)
            .expect("an enqueue request was sent");
        let payload: Value = serde_json::from_slice(&enqueue.body).expect("enqueue body is json");
        let files = payload["files"]
            .as_array()
            .expect("the batch carries its files");
        assert_eq!(1, files.len(), "only the audio file, not the cover art");
        assert_eq!(
            format!(r"{remote_dir}\01 - Brock Berrigan - Welcome Back.flac"),
            files[0]["filename"].as_str().expect("filename string"),
        );
    }

    #[tokio::test]
    async fn enqueue_counts_only_the_requested_directory_not_nested_entries() {
        // slskd can return the requested folder AND nested subdirectory entries in
        // the same array. The count gate must weigh only the requested folder's
        // audio (one file here); flattening the nested entry's two files would push
        // the live count to three and wrongly reject the grab as drifted.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"name": "Album", "files": [{"filename": "01.flac", "size": 100}]},
                {"name": r"Album\Bonus", "files": [
                    {"filename": "02.flac", "size": 100},
                    {"filename": "03.flac", "size": 100}
                ]}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;
        client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect("only the requested folder's single audio file is counted and enqueued");
        let requests = server.received_requests().await.expect("recorded requests");
        let enqueue = requests
            .iter()
            .find(|r| r.url.path() == BATCHES)
            .expect("an enqueue request was sent");
        let payload: Value = serde_json::from_slice(&enqueue.body).expect("enqueue body is json");
        let files = payload["files"]
            .as_array()
            .expect("the batch carries its files");
        assert_eq!(
            1,
            files.len(),
            "nested-subdirectory files must not be enqueued"
        );
        assert_eq!(
            r"Album\01.flac",
            files[0]["filename"].as_str().expect("filename string"),
        );
    }

    #[tokio::test]
    async fn enqueue_fails_closed_when_the_requested_directory_is_absent() {
        // The peer returns a listing that does not include the requested folder
        // (only an unrelated entry). With nothing to count against the match-time
        // expectation, the grab must be refused rather than guessing at an entry.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"name": r"Some\Other Folder", "files": [{"filename": "01.flac", "size": 100}]}
            ])))
            .mount(&server)
            .await;
        assert!(matches!(
            client_for(&server)
                .enqueue(peer_folder("peer", "Album", Some(1)))
                .await,
            Err(DownloadError::CopyRefused {
                fault: CopyFault::Peer,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn enqueue_rejects_a_traversal_shaped_listing_filename() {
        // Defense-in-depth: slskd's directory listing returns each file's
        // name RELATIVE to the requested folder — a bare component with no
        // separator. A separator- or
        // traversal-bearing listing filename is a drifted or hostile peer response;
        // forwarding it verbatim would point the enqueue at an arbitrary remote
        // path, so the grab fails closed and no enqueue request is sent.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": r"..\..\..\Windows\evil.flac", "size": 100}]
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;
        assert!(
            matches!(
                client_for(&server)
                    .enqueue(peer_folder("peer", "Album", Some(1)))
                    .await,
                Err(DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    ..
                })
            ),
            "a traversal-shaped listing filename must be rejected before enqueue",
        );
        assert!(
            !server
                .received_requests()
                .await
                .expect("recorded requests")
                .iter()
                .any(|r| r.url.path() == BATCHES),
            "no enqueue request is sent for a rejected grab",
        );
    }

    async fn forbid_enqueue(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn enqueue_rejects_a_folder_listing_slskd_fails_on_the_peer() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(500)
                    .set_body_string("Failed to establish a direct or indirect message connection"),
            )
            .mount(&server)
            .await;
        forbid_enqueue(&server).await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("a peer that never answered cannot be grabbed");

        let DownloadError::CopyRefused {
            reason,
            fault: CopyFault::Peer,
        } = err
        else {
            panic!("a peer failure is not slskd being unreachable: {err:?}");
        };
        assert_eq!(
            PEER_SILENT, reason,
            "the fixed peer-silent reason, never slskd's own error text"
        );
    }

    #[tokio::test]
    async fn enqueue_rejects_a_folder_listing_that_outlasts_its_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        forbid_enqueue(&server).await;
        let mut client = client_for(&server);
        client.listing_timeout = Duration::from_millis(100);

        let result = client.enqueue(peer_folder("peer", "Album", Some(1))).await;

        let Err(DownloadError::CopyRefused {
            reason,
            fault: CopyFault::Peer,
        }) = result
        else {
            panic!("slskd still waiting on the peer is not slskd being unreachable: {result:?}");
        };
        assert_eq!(
            PEER_SILENT, reason,
            "a listing slskd never answered in time is the peer staying silent"
        );
    }

    #[tokio::test]
    async fn enqueue_is_unreachable_when_slskd_refuses_the_connection() {
        let client = SoulseekClient::create(
            DownloadClientId::new(1),
            "slskd".to_owned(),
            BaseUrl::parse("http://127.0.0.1:1").expect("url"),
            None,
            None,
            PathMappings::default(),
            test_util::open_egress(),
        )
        .expect("create");

        let result = client.enqueue(peer_folder("peer", "Album", Some(1))).await;

        assert!(
            matches!(result, Err(DownloadError::Unreachable { .. })),
            "a refused connection is slskd being unreachable: {result:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_is_unreachable_when_the_batch_enqueue_fails_server_side() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": "01.flac", "size": 100}]
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let result = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await;

        assert!(
            matches!(result, Err(DownloadError::Unreachable { .. })),
            "a 5xx from any endpoint but the folder listing is slskd failing: {result:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_is_an_auth_failure_when_slskd_refuses_the_folder_listing_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        forbid_enqueue(&server).await;

        let result = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await;

        assert!(
            matches!(result, Err(DownloadError::AuthFailed { .. })),
            "a rejected api key on the folder listing is not a silent peer: {result:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_reports_each_folder_listing_failure_in_cider_s_words() {
        const REJECTED: &str = "download client rejected request: slskd answered the folder listing with a client error";
        for (answer, expected) in [
            (
                ResponseTemplate::new(400).set_body_string(SLSKD_MARK),
                format!("{REJECTED} (400 Bad Request)"),
            ),
            (
                ResponseTemplate::new(401).set_body_string(SLSKD_MARK),
                "download client authentication failed: slskd answered the folder listing with a \
                 client error (401 Unauthorized)"
                    .to_owned(),
            ),
            (
                ResponseTemplate::new(404).set_body_string(SLSKD_MARK),
                format!("{REJECTED} (404 Not Found)"),
            ),
            (
                ResponseTemplate::new(500).set_body_string(SLSKD_MARK),
                format!("the release's copy was refused: {PEER_SILENT}"),
            ),
            (
                ResponseTemplate::new(302).set_body_string(SLSKD_MARK),
                "download client unreachable: upstream 302 Found: slskd answered the folder \
                 listing with an unexpected status (302 Found)"
                    .to_owned(),
            ),
            (
                ResponseTemplate::new(200).set_body_json(serde_json::json!(SLSKD_MARK)),
                "download client error: slskd's answer to the folder listing did not decode \
                 (line 1, column 19)"
                    .to_owned(),
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/api/v0/users/peer/directory"))
                .respond_with(answer)
                .mount(&server)
                .await;
            forbid_enqueue(&server).await;

            let err = client_for(&server)
                .enqueue(peer_folder("peer", "Album", Some(1)))
                .await
                .expect_err("a folder slskd did not list cannot be grabbed");
            assert_eq!(
                expected,
                err.to_string(),
                "the listing's failure in cider's words, never slskd's answer",
            );
        }
    }

    #[tokio::test]
    async fn a_failed_enqueue_reason_never_repeats_slskds_listing_text() {
        let server = MockServer::start().await;
        // slskd 0.26.2 answers a listing of an offline peer with 404 and the
        // exception's message, which names the peer, as the body.
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_string("User MARK_SLSKD_TEXT appears to be offline"),
            )
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("an offline peer fails the grab");

        assert!(
            !err.to_string().contains("MARK_SLSKD_TEXT"),
            "a failed enqueue's reason is cider's own words, never slskd's text: {err}"
        );
    }

    #[tokio::test]
    async fn a_soulseek_item_enqueue_queues_only_the_named_file() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": r"Music\Comp", "files": [
                {"filename": "01 - One.flac", "size": 100},
                {"filename": "02 - Two.flac", "size": 200},
                {"filename": "cover.jpg", "size": 5}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(1)
            .mount(&server)
            .await;

        let handle = client_for(&server)
            .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
            .await
            .expect("the named file is queued");

        assert_eq!(
            batch_external_id("peer", r"Music\Comp"),
            handle.external_id,
            "the item's handle is its folder's batch handle",
        );
        assert_eq!(
            vec![serde_json::json!({
                "username": "peer",
                "files": [{"filename": r"Music\Comp\02 - Two.flac", "size": 200}],
                "options": {"destination": "Comp"}
            })],
            batch_bodies(&server).await,
            "only the named file is queued, into the folder's own destination",
        );
    }

    #[tokio::test]
    async fn a_soulseek_item_enqueue_refuses_a_file_the_peer_no_longer_lists() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": r"Music\Comp", "files": [
                {"filename": "01 - One.flac", "size": 100}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
            .await
            .expect_err("a file the peer no longer lists is refused");

        assert!(
            matches!(
                &err,
                DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    reason,
                } if reason == FILE_NOT_LISTED
            ),
            "the peer's refusal for a file it no longer lists: {err:?}",
        );
    }

    #[tokio::test]
    async fn a_soulseek_item_enqueue_refuses_a_folder_the_peer_no_longer_lists() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": r"Music\Other", "files": [
                {"filename": "02 - Two.flac", "size": 100}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["t1"]))
            .expect(0)
            .mount(&server)
            .await;

        let err = client_for(&server)
            .enqueue(peer_file("peer", r"Music\Comp", "02 - Two.flac"))
            .await
            .expect_err("a folder the listing leaves out is refused");

        assert!(
            matches!(
                &err,
                DownloadError::CopyRefused {
                    fault: CopyFault::Peer,
                    reason,
                } if reason == FOLDER_NOT_LISTED
            ),
            "the peer's refusal for a folder its listing leaves out: {err:?}",
        );
    }

    #[test]
    fn a_peer_file_path_splits_at_its_last_separator_of_either_kind() {
        let split = |path| PeerFile::of(path).map(|file| (file.folder(), file.name()));
        assert_eq!(
            (
                Some((r"@@abc\Music\Comp", "05 - Five.flac")),
                Some(("Music/Comp", "05 - Five.flac")),
                None,
                None,
            ),
            (
                split(r"@@abc\Music\Comp\05 - Five.flac"),
                split("Music/Comp/05 - Five.flac"),
                split(r"Music\Comp\"),
                split(r"Music\Comp\.."),
            ),
            "the last separator of either kind splits folder from file; a folder or `..` names no file",
        );
    }

    #[tokio::test]
    async fn a_soulseek_item_from_a_disc_subfolder_is_listed_under_its_album_folder_handle() {
        let server = MockServer::start().await;
        mount_listing(
            &server,
            serde_json::json!([{"name": r"Music\Comp\CD2", "files": [
                {"filename": "04 - Four.flac", "size": 100},
                {"filename": "05 - Five.flac", "size": 100}
            ]}]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(batch_created(&["f2"]))
            .expect(1)
            .mount(&server)
            .await;
        mount_downloads(
            &server,
            serde_json::json!([{"username": "peer", "directories": [{
                "directory": r"Music\Comp\CD2",
                "files": [record("f2", r"Music\Comp\CD2\05 - Five.flac", "Completed, Succeeded")]
            }]}]),
        )
        .await;
        let client = client_with_dir(&server, Some(PathBuf::from("/downloads")));

        let handle = client
            .enqueue(peer_file("peer", r"Music\Comp\CD2", "05 - Five.flac"))
            .await
            .expect("the disc folder's file is queued");
        let items = client.queue().await.expect("the queue reads");

        assert_eq!(
            "Comp/Disc 2",
            batch_bodies(&server).await[0]["options"]["destination"],
            "the file lands in the album folder's own disc folder",
        );
        assert_eq!(
            vec![(handle, PathBuf::from("/downloads/Comp"))],
            items
                .into_iter()
                .map(|item| (item.handle, item.content_path))
                .collect::<Vec<_>>(),
            "the queue lists the grab under the handle it returned, at the album folder",
        );
        assert_eq!(
            PathBuf::from("/downloads/Comp/Disc 2/05 - Five.flac"),
            PathBuf::from("/downloads/Comp").join(
                PeerFile::of(r"Music\Comp\CD2\05 - Five.flac")
                    .expect("the link names a file in a disc folder")
                    .content_file()
            ),
            "the content path joined with the file's content path is where the batch writes it",
        );
    }

    #[tokio::test]
    async fn a_soulseek_item_from_a_disc_subfolder_is_removed_with_its_file() {
        let tmp = TempDir::new().expect("a temporary downloads directory");
        let host_root = tmp.path().join("dl");
        write_files(&host_root.join("Comp").join("Disc 2"), &["05 - Five.flac"]);
        let server = MockServer::start().await;
        mount_batch(
            &server,
            listing(
                r"Music\Comp\CD2",
                &[record(
                    "f2",
                    r"Music\Comp\CD2\05 - Five.flac",
                    "Completed, Succeeded",
                )],
            ),
        )
        .await;
        expect_removal(&server, &["f2"]).await;
        let mappings = PathMappings::from_pairs([(
            "/downloads".to_owned(),
            host_root.to_str().expect("utf-8 tempdir").to_owned(),
        )]);

        client_full(&server, Some(PathBuf::from("/downloads")), mappings)
            .remove(&batch_handle(r"Music\Comp"), true)
            .await
            .expect("the item's record and file are deleted");

        assert!(
            !host_root.join("Comp").exists(),
            "the file goes, then its emptied disc folder and album folder",
        );
    }

    async fn mount_downloads(server: &MockServer, users: Value) {
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(users))
            .mount(server)
            .await;
    }

    async fn mount_batch(server: &MockServer, users: Value) {
        let completions: Vec<Value> = users
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|user| user["directories"].as_array().into_iter().flatten())
            .flat_map(|directory| {
                let destination =
                    AlbumFolder::of(directory["directory"].as_str().expect("a directory"))
                        .destination();
                directory["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|file| file["state"] == "Completed, Succeeded")
                    .map(|file| {
                        let name = sanitise_component(last_component(
                            file["filename"].as_str().expect("a name"),
                        ));
                        completion(
                            file["id"].as_str().expect("an id"),
                            &format!("/downloads/{destination}/{name}"),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        mount_downloads(server, users).await;
        mount_events(server, &completions).await;
    }

    async fn mount_events(server: &MockServer, events: &[Value]) {
        Mock::given(method("GET"))
            .and(path("/api/v0/events"))
            .respond_with(ResponseTemplate::new(200).set_body_json(events))
            .mount(server)
            .await;
    }

    fn completion(id: &str, local_filename: &str) -> Value {
        serde_json::json!({
            "timestamp": "2026-11-21T10:42:00.1234567",
            "type": "DownloadFileComplete",
            "data": serde_json::json!({
                "version": 0,
                "localFilename": local_filename,
                "remoteFilename": r"Music\Album\01.flac",
                "transfer": {"id": id, "size": AUDIO.len(), "state": "Completed, Succeeded"},
            })
            .to_string(),
            "id": "0e8ee5f2-d95f-43aa-8951-713d3013a232",
        })
    }

    async fn mount_event_page(server: &MockServer, offset: &str, events: Vec<Value>) {
        Mock::given(method("GET"))
            .and(path("/api/v0/events"))
            .and(query_param("offset", offset))
            .and(query_param("limit", "1000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(events))
            .expect(1)
            .mount(server)
            .await;
    }

    fn full_page(timestamp: &str) -> Vec<Value> {
        (0..1000)
            .map(|n| {
                timed(
                    completion(&format!("o{n}"), &format!("/downloads/Other/{n}.flac")),
                    timestamp,
                )
            })
            .collect()
    }

    fn timed(mut event: Value, timestamp: &str) -> Value {
        event["timestamp"] = Value::from(timestamp);
        event
    }

    fn ended_record(id: &str, ended_at: &str) -> Value {
        let mut file = record(id, r"Music\Album\01.flac", "Completed, Succeeded");
        file["endedAt"] = Value::from(ended_at);
        file
    }

    async fn mount_listing(server: &MockServer, entries: Value) {
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(ResponseTemplate::new(200).set_body_json(entries))
            .mount(server)
            .await;
    }

    async fn mount_listing_of(server: &MockServer, directory: &str, entries: Value, times: u64) {
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .and(wiremock::matchers::body_json(
                serde_json::json!({"directory": directory}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(entries))
            .expect(times)
            .mount(server)
            .await;
    }

    async fn mount_slow_listings(server: &MockServer, delay: Duration) {
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(move |request: &Request| {
                let directory = serde_json::from_slice::<Value>(&request.body)
                    .ok()
                    .and_then(|body| body["directory"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{
                        "name": directory,
                        "files": [{"filename": "01.flac", "size": 1}]
                    }]))
                    .set_delay(delay)
            })
            .mount(server)
            .await;
    }

    // slskd 0.26.2's batch route: it takes the peer, each file's name and size
    // and the destination, and answers 400 when one request names a file twice.
    async fn mount_slskd_batches(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(|request: &Request| batch_filenames(request).is_some())
            .respond_with(|request: &Request| {
                let filenames = batch_filenames(request).unwrap_or_default();
                let distinct: BTreeSet<&String> = filenames.iter().collect();
                if distinct.len() < filenames.len() {
                    ResponseTemplate::new(400)
                        .set_body_string("Two or more files in the request are repeated")
                } else {
                    let ids: Vec<String> = (0..filenames.len()).map(|n| format!("t{n}")).collect();
                    batch_created(&ids.iter().map(String::as_str).collect::<Vec<_>>())
                }
            })
            .mount(server)
            .await;
    }

    fn batch_filenames(request: &Request) -> Option<Vec<String>> {
        let body: Value = serde_json::from_slice(&request.body).ok()?;
        body["username"].as_str()?;
        body["options"]["destination"].as_str()?;
        body["files"]
            .as_array()?
            .iter()
            .map(|file| {
                file["size"].as_u64()?;
                file["filename"].as_str().map(str::to_owned)
            })
            .collect()
    }

    fn batch_created(transfer_ids: &[&str]) -> ResponseTemplate {
        let transfers: Vec<Value> = transfer_ids
            .iter()
            .map(|id| serde_json::json!({"id": id, "username": "peer"}))
            .collect();
        ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {
                "id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11",
                "username": "peer",
                "transfers": transfers,
            },
            "failures": [],
        }))
    }

    async fn batch_bodies(server: &MockServer) -> Vec<Value> {
        server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .filter(|request| request.url.path() == BATCHES)
            .map(|request| serde_json::from_slice(&request.body).expect("batch body is json"))
            .collect()
    }

    async fn forbid_peer_enqueue(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path(PEER_ENQUEUE))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(server)
            .await;
    }

    fn two_disc_listing() -> Value {
        serde_json::json!([
            {"name": r"Music\Album", "files": [{"filename": "cover.jpg", "size": 5}]},
            {"name": r"Music\Album\CD1", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "02.flac", "size": 100}
            ]},
            {"name": r"Music\Album\CD2", "files": [
                {"filename": "01.flac", "size": 100},
                {"filename": "booklet.pdf", "size": 5}
            ]},
            {"name": r"Music\Album\Scans", "files": [{"filename": "front.flac", "size": 100}]}
        ])
    }

    async fn mount_two_disc_enqueue(server: &MockServer, second: ResponseTemplate) {
        mount_listing(
            server,
            serde_json::json!([
                {"name": r"Music\Album", "files": []},
                {"name": r"Music\Album\CD1", "files": [{"filename": "01.flac", "size": 100}]},
                {"name": r"Music\Album\CD2", "files": [
                    {"filename": "01.flac", "size": 100},
                    {"filename": "02.flac", "size": 100}
                ]}
            ]),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({"options": {"destination": "Album/Disc 1"}}),
            ))
            .respond_with(batch_created(&["t1"]))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({"options": {"destination": "Album/Disc 2"}}),
            ))
            .respond_with(second)
            .mount(server)
            .await;
    }

    async fn refused_two_disc_enqueue(second: ResponseTemplate) -> String {
        let server = MockServer::start().await;
        mount_two_disc_enqueue(&server, second).await;
        expect_transfer_deletes(&server, &["t1"], "true", 1).await;
        let err = client_for(&server)
            .enqueue(disc_split(
                r"Music\Album",
                3,
                &[r"Music\Album\CD1", r"Music\Album\CD2"],
            ))
            .await
            .expect_err("a refused disc fails the whole album");
        server.verify().await;
        err.to_string()
    }

    fn two_disc_downloads(first: &str, second: &str) -> Value {
        serde_json::json!([{"username": "peer", "directories": [
            {"directory": r"Music\Album\CD1", "files": [record("f1", r"Music\Album\CD1\01.flac", first)]},
            {"directory": r"Music\Album\CD2", "files": [record("f2", r"Music\Album\CD2\01.flac", second)]}
        ]}])
    }

    async fn expect_removal(server: &MockServer, ids: &[&str]) {
        expect_transfer_deletes(server, ids, "false", 1).await;
        expect_transfer_deletes(server, ids, "true", 1).await;
    }

    async fn expect_record_drops(server: &MockServer, ids: &[&str]) {
        expect_transfer_deletes(server, ids, "true", 1).await;
        forbid_transfer_deletes(server, "false").await;
    }

    async fn expect_cancels_keeping_records(server: &MockServer, ids: &[&str]) {
        expect_transfer_deletes(server, ids, "false", 1).await;
        forbid_transfer_deletes(server, "true").await;
    }

    async fn expect_transfer_deletes(server: &MockServer, ids: &[&str], remove: &str, times: u64) {
        for id in ids {
            Mock::given(method("DELETE"))
                .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
                .and(query_param("remove", remove))
                .respond_with(ResponseTemplate::new(204))
                .expect(times)
                .mount(server)
                .await;
        }
    }

    async fn forbid_transfer_deletes(server: &MockServer, remove: &str) {
        Mock::given(method("DELETE"))
            .and(query_param("remove", remove))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(server)
            .await;
    }

    fn batch_handle(remote_dir: &str) -> DownloadHandle {
        DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: batch_external_id("peer", remote_dir),
        }
    }

    fn record(id: &str, filename: &str, state: &str) -> Value {
        serde_json::json!({
            "id": id, "filename": filename, "state": state,
            "size": AUDIO.len(), "bytesTransferred": AUDIO.len()
        })
    }

    fn listing(directory: &str, files: &[Value]) -> Value {
        serde_json::json!([
            {"username": "peer", "directories": [{"directory": directory, "files": files}]}
        ])
    }

    fn write_files(dir: &Path, names: &[&str]) {
        std::fs::create_dir_all(dir).expect("create the directory");
        for name in names {
            std::fs::write(dir.join(name), AUDIO).expect("write the file");
        }
    }

    fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate {
        move |request: &Request| {
            ResponseTemplate::new(status).set_body_string(format!(
                "{}\n{} {}\n{:?}",
                String::from_utf8_lossy(&request.body),
                request.method,
                request.url,
                request.headers,
            ))
        }
    }

    const ECHOED_KEY: &str = "slskd-api-key-secret";

    fn client_with_key(server: &MockServer) -> SoulseekClient {
        SoulseekClient::create(
            DownloadClientId::new(1),
            "slskd".to_owned(),
            BaseUrl::parse(&server.uri()).expect("url"),
            Some(ECHOED_KEY.to_owned()),
            None,
            PathMappings::default(),
            test_util::open_egress(),
        )
        .expect("create")
    }

    #[tokio::test]
    async fn health_error_never_carries_the_echoed_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(echo(401))
            .mount(&server)
            .await;
        let err = client_with_key(&server)
            .health()
            .await
            .expect_err("a 401 fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(ECHOED_KEY),
            "error must not contain the api key: {rendered}"
        );
        assert!(
            rendered.contains("slskd answered the health check with a client error (401"),
            "the error is cider's own words: {rendered}"
        );
        assert!(
            matches!(err, DownloadError::AuthFailed { .. }),
            "the upstream error maps to AuthFailed: {err:?}"
        );
    }

    #[tokio::test]
    async fn batch_enqueue_error_never_carries_the_echoed_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/users/peer/directory"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": "Album",
                    "files": [{"filename": "01.flac", "size": 100}]
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(BATCHES))
            .respond_with(echo(400))
            .mount(&server)
            .await;
        let err = client_with_key(&server)
            .enqueue(peer_folder("peer", "Album", Some(1)))
            .await
            .expect_err("a 400 on the batch enqueue fails");
        let rendered = format!("{err} {err:?}");
        assert!(
            !rendered.contains(ECHOED_KEY),
            "error must not contain the api key: {rendered}"
        );
        assert!(
            matches!(err, DownloadError::Rejected { .. }),
            "the upstream error maps to Rejected: {err:?}"
        );
    }
}
