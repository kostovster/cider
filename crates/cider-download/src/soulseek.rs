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
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::redact;
use cider_common::slsk::{self, API_KEY_HEADER, SEPARATORS, SlskAddress, SlskdApplication};
use cider_core::{AudioFormat, DownloadClientKind};
use cider_http::egress::EgressGuard;
use cider_http::error;
use jiff::Timestamp;
use reqwest::{Client, Method, RequestBuilder};
use tokio::sync::{Semaphore, SemaphorePermit};
use url::Url;

use crate::client::{
    self, Connection, CopyFault, DownloadClient, DownloadClientId, DownloadError, DownloadHandle,
    EnqueueRequest, FileSelection, NetworkSession, QueueItem, QueueState, ReleaseUrl,
    TransferOutcome,
};
use crate::endpoint::ClientEndpoint;
use crate::finished_output::FinishedOutput;
use crate::http_client;
use crate::path_mapping::PathMappings;

mod address;
mod call;
mod removal;
mod state;
mod wire;

pub use self::address::{AlbumFolder, PeerFile, is_bare_name, is_soulseek_handle};
use self::call::{PEER_SILENT, SlskdCall};
use self::state::FileState;
use self::wire::{
    BatchEnqueued, BatchOptions, BatchRequest, DirectoryRequest, EnqueueFile,
    SlskdDirectoryDownloads, SlskdDirectoryListing, SlskdFile, SlskdUserDownloads,
};

// slskd holds the listing open while it dials the peer and answers an offline one only after about 11s, past the shared 10s default, which would read a dead peer as a dead slskd.
const LISTING_TIMEOUT: Duration = Duration::from_secs(15);
// Bounds all of one grab's folder listings, whose count the peer's search answer sets; twice one listing's, so a two-disc copy gets each disc the time one folder had.
const GRAB_LISTINGS_TIMEOUT: Duration = LISTING_TIMEOUT.saturating_mul(2);
const NOT_A_BATCH_HANDLE: &str = "not a Soulseek batch handle";
const DOWNLOADS_SEGMENTS: [&str; 4] = ["api", "v0", "transfers", "downloads"];
const BATCHES_SEGMENTS: [&str; 5] = ["api", "v0", "transfers", "downloads", "batches"];
const APPLICATION_SEGMENTS: [&str; 3] = ["api", "v0", "application"];
const SERVER_SEGMENTS: [&str; 3] = ["api", "v0", "server"];
const USERS_SEGMENTS: [&str; 3] = ["api", "v0", "users"];
const DIRECTORY_SEGMENT: &str = "directory";
const QUERY_REMOVE: &str = "remove";
const FOLDER_NOT_LISTED: &str = "the peer directory listing did not include the requested folder";
const FILE_NOT_LISTED: &str = "the peer folder no longer lists the file the grab names";
const DISC_TWICE: &str = "the peer folder holds two disc folders of one number";
const OVERFLOWING_SIZES: &str = "slskd reported file sizes that sum past what cider counts";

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
        let remote_folder = address::last_component(&album.album).to_owned();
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
                        state::aggregate_state(&album.files, now),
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
        let response = error::send(request)
            .await
            .map_err(call::map_listing_send_error)?;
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
                    .find(|listing| address::dir_names_match(folder, &listing.name))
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
        removal::summarise_deletes(what, outcomes)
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
                        state::map_file_state(&file.state)
                            == FileState::Ended(TransferOutcome::TimedOut)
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
            .filter(|(folder, _listing)| address::dir_names_match(remote_dir, folder.album()))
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
            .find(|listing| address::dir_names_match(remote_dir, &listing.name))
            .ok_or_else(|| DownloadError::CopyRefused {
                reason: FOLDER_NOT_LISTED.to_owned(),
                fault: CopyFault::Peer,
            })?;
        let mut batch = Self::of_folder(AlbumFolder::of(remote_dir), listing)?;
        let wanted: BTreeSet<String> = names
            .iter()
            .map(|name| address::join_remote_path(&listing.name, name))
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
                if address::is_bare_name(&file.filename) {
                    // The search left a file with a control character out of the
                    // count its match recorded, so it must not count here either.
                    (!slsk::has_control_char(&file.filename)).then(|| {
                        Ok(EnqueueFile {
                            filename: address::join_remote_path(&listing.name, &file.filename),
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

// An album batch enqueues only the files the import can land.
fn is_audio(filename: &str) -> bool {
    let name = filename.rsplit(SEPARATORS).next().unwrap_or(filename);
    AudioFormat::of_file_name(name).is_some()
}

fn transfer_ids<'dirs>(
    directories: &'dirs [&SlskdDirectoryDownloads],
) -> impl Iterator<Item = &'dirs str> + use<'dirs> {
    directories
        .iter()
        .flat_map(|directory| &directory.files)
        .map(|file| file.id.as_str())
}

#[cfg(test)]
mod test;
