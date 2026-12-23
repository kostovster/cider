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
        let (state, size_bytes, downloaded_bytes) = sum(SlskdFile::size_or_zero)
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
                size: file.size_or_zero(),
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
                        size: file.size_or_zero(),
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
                            size: file.size_or_zero(),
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
    #[serde(default, deserialize_with = "slsk::stated_number")]
    size: Option<u64>,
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

    fn size_or_zero(&self) -> u64 {
        self.size.unwrap_or_default()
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
mod test;
