//! The download queue: reads it from the clients, and pauses, resumes and
//! removes its items.

use std::collections::BTreeSet;
use std::sync::Arc;

use cider_core::GrabTargetKind;
use cider_download::{
    DownloadClient, DownloadClientExt as _, DownloadClientId, DownloadHandle, QueueItem,
    QueueState, TransferFailures,
};
use cider_storage::{DownloadClientRecord, Storage};
use futures_util::future;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AdapterCache;
use crate::adapters;
use crate::error::SearchServiceError;

use super::SearchService;

/// Normalised lifecycle state of a queue item, in a wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum QueueStateView {
    /// Waiting in the client's queue.
    Queued,
    /// Actively transferring.
    Downloading,
    /// Paused.
    Paused,
    /// Transfer finished.
    Completed,
    /// The transfer ended and the client is finishing the files (moving,
    /// verifying, repairing, unpacking).
    Relocating,
    /// The client reported an error.
    Errored {
        /// Client-supplied failure reason.
        reason: String,
        /// Why it errored, as far as the client says. Not part of the wire
        /// contract.
        #[serde(skip)]
        cause: ErrorCause,
    },
    /// Present in a prior snapshot but dropped by the client.
    Removed,
}

/// Why a download errored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ErrorCause {
    /// Only the client's own words say why.
    #[default]
    Unspecified,
    /// The files of a peer-folder batch did not transfer, counted by why.
    Undelivered(TransferFailures),
    /// The Usenet provider no longer holds enough of the post to complete it.
    DeadPost,
}

impl From<&QueueState> for QueueStateView {
    fn from(state: &QueueState) -> Self {
        match state {
            QueueState::Queued => Self::Queued,
            QueueState::Downloading => Self::Downloading,
            QueueState::Paused => Self::Paused,
            QueueState::Completed | QueueState::PartiallyCompleted { .. } => Self::Completed,
            QueueState::Relocating => Self::Relocating,
            QueueState::Errored { reason } => Self::Errored {
                reason: reason.clone(),
                cause: ErrorCause::Unspecified,
            },
            QueueState::DeadPost { reason } => Self::Errored {
                reason: reason.clone(),
                cause: ErrorCause::DeadPost,
            },
            QueueState::Undelivered { failures } => Self::Errored {
                reason: failures.to_string(),
                cause: ErrorCause::Undelivered(*failures),
            },
            QueueState::Removed => Self::Removed,
        }
    }
}

/// One queue item in a wire shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct QueueItemView {
    /// Client-side handle id (a qBittorrent info-hash, a SABnzbd `nzo_id`, an
    /// NZBGet `<NZBID>:<digest>` or a Soulseek batch id).
    pub id: String,
    /// Download-client row id this item was fetched from, stamped by
    /// [`SearchService::queue`] as it aggregates across every enabled client.
    /// Lets a consumer attribute an item to its originating client, which
    /// the handle alone cannot: two enabled clients of the same kind can report
    /// the same info-hash for two separate physical downloads, and the reconciler
    /// must judge each grab against its own client's queue. `#[serde(skip)]`
    /// — an internal reconciliation key, not part of the queue wire contract, so
    /// it never reaches the dashboard.
    #[serde(skip)]
    pub client_id: i64,
    /// Display name.
    pub name: String,
    /// Operator-facing display name of the download client this item belongs to.
    pub client: String,
    /// Client-side category.
    pub category: String,
    /// Completion fraction in `0.0..=1.0`.
    pub progress: f32,
    /// Normalised lifecycle state.
    pub state: QueueStateView,
    /// Total size in bytes.
    pub size_bytes: u64,
    /// Bytes transferred so far.
    pub downloaded_bytes: u64,
    /// Current download rate in bytes per second, as reported by the client.
    pub speed_bytes_per_sec: u64,
    /// Estimated seconds to completion, when the client reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
    /// Where the item is being written.
    pub save_path: String,
    /// Library movie row this download lands into, resolved from the grab that
    /// created it, or `None` for a series/album/unmatched item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie_id: Option<i64>,
    /// Library series row this download lands into, resolved from the grab that
    /// created it, or `None` for a movie/album/unmatched item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<i64>,
    /// Poster URL of the resolved movie/series, or `None` when unmatched or the
    /// title carries no poster. Lets the queue surfaces show cover art without a
    /// second per-item fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    /// Library album row this download lands into, resolved from the grab that
    /// created it, or `None` for a movie/series/unmatched item and for a grab
    /// whose album was deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<i64>,
    /// Owning artist of the resolved album, or `None` when unmatched or the
    /// album row no longer exists. Lets the queue surfaces group a music
    /// download under its artist without a second per-item fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<i64>,
    /// Title of the resolved movie, series or album, or `None` when unmatched
    /// or the library row no longer exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Name of the resolved album's artist, or `None` for a movie, a series,
    /// an unmatched item or an album row that no longer exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
}

impl QueueItemView {
    fn from_item(item: &QueueItem) -> Self {
        Self {
            id: item.handle.external_id.clone(),
            client_id: item.handle.client_id.row(),
            name: item.name.clone(),
            client: item.client.clone(),
            category: item.category.clone(),
            progress: item.progress,
            state: QueueStateView::from(&item.state),
            size_bytes: item.size_bytes,
            downloaded_bytes: item.downloaded_bytes,
            speed_bytes_per_sec: item.speed_bytes_per_sec,
            eta_secs: item.eta.map(|d| d.as_secs()),
            save_path: item.save_path.to_string_lossy().into_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }
}

// How long a queue read waits for a client: its own time limits and retries, or
// the few seconds somebody waiting has.
#[derive(Clone, Copy)]
enum Patience {
    Full,
    Prompt,
}

struct HandleOnClient {
    handle: DownloadHandle,
    client: Arc<dyn DownloadClient>,
}

impl HandleOnClient {
    fn new(
        clients: &AdapterCache,
        record: &DownloadClientRecord,
        external_id: &str,
    ) -> Result<Self, SearchServiceError> {
        Ok(Self {
            handle: DownloadHandle {
                client_id: DownloadClientId::new(record.id),
                external_id: external_id.to_owned(),
            },
            client: adapters::cached_download_client(clients, record)?,
        })
    }
}

impl SearchService<'_> {
    /// Every enabled download client's queue, lowest id first; never a partial view.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when none is enabled;
    /// [`SearchServiceError::EgressBlocked`] when the egress policy refuses a
    /// client's URL, else the first unreadable client's error;
    /// [`SearchServiceError::Storage`].
    pub async fn queue(&self) -> Result<Vec<QueueItemView>, SearchServiceError> {
        self.every_queue(Patience::Full).await
    }

    /// Every enabled download client's queue, lowest id first, for a caller
    /// that somebody waits on; never a partial view.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`](cider_download::DownloadError::NoAnswer) when a client takes no connection or more
    /// than a few seconds, [`SearchServiceError::NoDownloadClient`] when none
    /// is enabled, any other [`SearchServiceError`] when a queue does not read.
    pub async fn prompt_queue(&self) -> Result<Vec<QueueItemView>, SearchServiceError> {
        self.every_queue(Patience::Prompt).await
    }

    async fn every_queue(
        &self,
        patience: Patience,
    ) -> Result<Vec<QueueItemView>, SearchServiceError> {
        let records = self.enabled_download_clients().await?;
        if records.is_empty() {
            return Err(SearchServiceError::NoDownloadClient);
        }
        let reads = future::join_all(records.iter().map(|record| async move {
            let client = adapters::cached_download_client(&self.clients, record)?;
            let queue = match patience {
                Patience::Full => client.queue().await,
                Patience::Prompt => client.prompt_queue().await,
            };
            queue.map_err(SearchServiceError::from)
        }))
        .await;
        let mut items: Vec<QueueItemView> = Vec::new();
        let mut failures: Vec<SearchServiceError> = Vec::new();
        for read in reads {
            match read {
                Ok(queue) => items.extend(queue.iter().map(QueueItemView::from_item)),
                Err(failure) => failures.push(failure),
            }
        }
        // A refused address is the operator's configuration, whichever client else is silent.
        failures.sort_by_key(|error| !matches!(error, SearchServiceError::EgressBlocked(_)));
        match failures.into_iter().next() {
            Some(failure) => Err(failure),
            None => resolve_queue_media(self.storage, &mut items)
                .await
                .map(|()| items),
        }
    }

    /// The queue of one stored download client.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when what its downloads are for cannot
    /// be read; any other error is the client's.
    pub async fn client_queue(
        &self,
        record: &DownloadClientRecord,
    ) -> Result<Vec<QueueItemView>, SearchServiceError> {
        let queue = adapters::cached_download_client(&self.clients, record)?
            .queue()
            .await?;
        let mut items: Vec<QueueItemView> = queue.iter().map(QueueItemView::from_item).collect();
        resolve_queue_media(self.storage, &mut items).await?;
        Ok(items)
    }

    /// Pause a queue item by its client-side handle id.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`](cider_download::DownloadError::NoAnswer) when a client takes no connection or more
    /// than a few seconds for its queue, any other [`SearchServiceError`] when
    /// a queue does not read or the client holding the item refuses.
    pub async fn pause(&self, external_id: &str) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        target.client.pause(&target.handle).await?;
        Ok(())
    }

    /// Resume a queue item by its client-side handle id.
    ///
    /// # Errors
    /// [`DownloadError::NoAnswer`](cider_download::DownloadError::NoAnswer) when a client takes no connection or more
    /// than a few seconds for its queue, any other [`SearchServiceError`] when
    /// a queue does not read or the client holding the item refuses.
    pub async fn resume(&self, external_id: &str) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        target.client.resume(&target.handle).await?;
        Ok(())
    }

    /// Remove a queue item by its client-side handle id, optionally deleting
    /// its files, for the operator: a running download goes though a grab waits
    /// on it.
    ///
    /// # Errors
    /// [`SearchServiceError::StillGrabbed`] for a finished job whose completed
    /// output a grab still waits on, [`DownloadError::NoAnswer`](cider_download::DownloadError::NoAnswer) for a client
    /// silent for a few seconds, any other [`SearchServiceError`] as it fails.
    pub async fn remove(
        &self,
        external_id: &str,
        delete_files: bool,
    ) -> Result<(), SearchServiceError> {
        let target = self.queued(external_id).await?;
        crate::removal::remove_on_request(
            self.storage,
            target.client.as_ref(),
            &target.handle,
            delete_files,
        )
        .await
    }

    async fn queued(&self, external_id: &str) -> Result<HandleOnClient, SearchServiceError> {
        let record = self.resolve_queue_client(external_id).await?;
        HandleOnClient::new(&self.clients, &record, external_id)
    }

    // Two same-kind clients can report the same info-hash for two distinct downloads, so a first-enabled resolve could pause/resume/remove the wrong instance.
    async fn resolve_queue_client(
        &self,
        external_id: &str,
    ) -> Result<DownloadClientRecord, SearchServiceError> {
        let owners: BTreeSet<i64> = self
            .prompt_queue()
            .await?
            .into_iter()
            .filter(|item| item.id == external_id)
            .map(|item| item.client_id)
            .collect();
        let mut reporters = owners.iter().copied();
        let chosen = match (reporters.next(), reporters.next()) {
            // No enabled client reports the handle: fall back to the first enabled
            // client — a stale/gone handle behaves as before.
            (None, _) => return self.enabled_download_client().await,
            (Some(only), None) => only,
            (Some(_), Some(_)) => self.disambiguate_queue_owner(external_id, &owners).await?,
        };
        self.client_row(chosen).await
    }

    async fn client_row(&self, id: i64) -> Result<DownloadClientRecord, SearchServiceError> {
        self.storage
            .download_clients()
            .by_id(id)
            .await?
            .ok_or(SearchServiceError::NoDownloadClient)
    }

    // A handle no grab claims — or whose grab points at a client not among the reporters — is rejected as ambiguous: guessing could act on the wrong live download.
    async fn disambiguate_queue_owner(
        &self,
        external_id: &str,
        owners: &BTreeSet<i64>,
    ) -> Result<i64, SearchServiceError> {
        let claimed = self
            .storage
            .grab_history()
            .by_external_id(external_id)
            .await?
            .map(|grab| grab.download_client);
        match claimed {
            Some(client_id) if owners.contains(&client_id) => Ok(client_id),
            _ => Err(SearchServiceError::Invalid(format!(
                "queue handle is reported by {} download clients and no grab \
                 unambiguously claims it; refusing to guess which to act on",
                owners.len(),
            ))),
        }
    }

    /// Remove a queue item from the download client with row id `download_client`,
    /// with its files when `delete_files`.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when the client row is absent,
    /// [`SearchServiceError::StillGrabbed`] while an open grab waits on the
    /// download, else a read or client failure.
    pub async fn remove_on_client(
        &self,
        download_client: i64,
        external_id: &str,
        delete_files: bool,
    ) -> Result<(), SearchServiceError> {
        let target = self.handle_on_client(download_client, external_id).await?;
        crate::removal::remove_from_client(
            self.storage,
            target.client.as_ref(),
            &target.handle,
            delete_files,
        )
        .await
    }

    /// Resume a queue item on the download client with row id `download_client`.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when the client row is absent,
    /// [`SearchServiceError::Storage`] on a read failure, [`SearchServiceError::EgressBlocked`]
    /// or [`SearchServiceError::ParseDownloadClientUrl`] when the stored client cannot be
    /// built, [`SearchServiceError::Download`] on a client failure.
    pub async fn resume_on_client(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<(), SearchServiceError> {
        let target = self.handle_on_client(download_client, external_id).await?;
        target
            .client
            .resume(&target.handle)
            .await
            .map_err(Into::into)
    }

    async fn handle_on_client(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<HandleOnClient, SearchServiceError> {
        let record = self.client_row(download_client).await?;
        HandleOnClient::new(&self.clients, &record, external_id)
    }

    async fn enabled_download_client(&self) -> Result<DownloadClientRecord, SearchServiceError> {
        self.enabled_download_clients()
            .await?
            .into_iter()
            .next()
            .ok_or(SearchServiceError::NoDownloadClient)
    }

    async fn enabled_download_clients(
        &self,
    ) -> Result<Vec<DownloadClientRecord>, SearchServiceError> {
        self.storage
            .download_clients()
            .enabled()
            .await
            .map_err(Into::into)
    }
}

// One grab read, then one batched read per media kind and fact, so the cost
// does not grow with the queue. An item with no grab row, or whose library row
// is gone, keeps the facts it could not resolve as `None`.
async fn resolve_queue_media(
    storage: &Storage,
    items: &mut [QueueItemView],
) -> Result<(), SearchServiceError> {
    if items.is_empty() {
        return Ok(());
    }
    let external_ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
    let targets = storage
        .grab_history()
        .media_targets_for(&external_ids)
        .await?;
    if targets.is_empty() {
        return Ok(());
    }
    let mut movie_ids: Vec<i64> = Vec::new();
    let mut series_ids: Vec<i64> = Vec::new();
    let mut album_ids: Vec<i64> = Vec::new();
    for target in targets.values() {
        match target.kind {
            GrabTargetKind::Movie => movie_ids.push(target.id),
            GrabTargetKind::Series => series_ids.push(target.id),
            GrabTargetKind::Album => album_ids.push(target.id),
        }
    }
    let movie_posters = storage.movies().posters_for(&movie_ids).await?;
    let series_posters = storage.series().posters_for(&series_ids).await?;
    let album_artists = storage.albums().artists_for(&album_ids).await?;
    let album_covers = storage.albums().covers_for(&album_ids).await?;
    let movie_titles = storage.movies().titles_for(&movie_ids).await?;
    let series_titles = storage.series().titles_for(&series_ids).await?;
    let album_titles = storage.albums().titles_for(&album_ids).await?;
    for item in items {
        let Some(target) = targets.get(&item.id) else {
            continue;
        };
        match target.kind {
            GrabTargetKind::Movie => {
                item.movie_id = Some(target.id);
                item.poster_url = movie_posters.get(&target.id).cloned();
                item.title = movie_titles.get(&target.id).cloned();
            }
            GrabTargetKind::Series => {
                item.series_id = Some(target.id);
                item.poster_url = series_posters.get(&target.id).cloned();
                item.title = series_titles.get(&target.id).cloned();
            }
            GrabTargetKind::Album => {
                item.album_id = Some(target.id);
                item.artist_id = album_artists.get(&target.id).copied();
                item.poster_url = album_covers.get(&target.id).cloned();
                if let Some(album) = album_titles.get(&target.id) {
                    item.title = Some(album.title.clone());
                    item.artist = Some(album.artist.clone());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
