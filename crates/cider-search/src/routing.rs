//! Chooses the download client a grab sends its release to.

use std::sync::{Arc, OnceLock};

use cider_download::{DownloadClient, ReleaseUrl, ReleaseUrlKind};
use cider_storage::{DownloadClientRecord, Storage};
use tokio::sync::OnceCell;

use crate::AdapterCache;
use crate::adapters;
use crate::error::SearchServiceError;

const NZB_NEEDS_USENET_CLIENT: &str =
    "an .nzb release needs an enabled SABnzbd or NZBGet download client";

/// The download client a release was routed to.
#[derive(Clone)]
pub struct RoutedClient {
    /// The client's row id, which the grab is recorded against.
    pub id: i64,
    /// A handle to enqueue the release on.
    pub client: Arc<dyn DownloadClient>,
}

/// Chooses the download client a grab sends its release to.
#[async_trait::async_trait]
pub trait ClientRouter: Send + Sync {
    /// The client `release_url` routes to.
    ///
    /// # Errors
    /// [`SearchServiceError::NoDownloadClient`] when none is enabled,
    /// [`SearchServiceError::NoCapableClient`] when no enabled kind takes the
    /// release, the lowest-id such client's own failure when none of them can
    /// be used, or a read failure.
    async fn route(&self, release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError>;

    /// Whether a client that can be used takes a release sent as `kind`; a
    /// release of a kind answered false cannot be routed.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the client rows cannot be read.
    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError>;
}

/// The [`ClientRouter`] over the enabled download-client rows as they stand at
/// its first use.
///
/// A release goes to the lowest-id row whose kind takes it and whose client
/// builds; a row that does not build, egress-blocked or not, is passed over.
/// Each row's verdict is taken once per router.
pub struct StoredClients {
    storage: Storage,
    clients: AdapterCache,
    rows: OnceCell<Vec<StoredRow>>,
}

struct StoredRow {
    record: DownloadClientRecord,
    built: OnceLock<Result<Arc<dyn DownloadClient>, RowFault>>,
}

enum RowFault {
    Blocked(String),
    Unbuildable,
}

impl RowFault {
    const fn block_reason(&self) -> Option<&String> {
        match self {
            Self::Blocked(reason) => Some(reason),
            Self::Unbuildable => None,
        }
    }
}

impl StoredClients {
    /// A router over `storage`'s client rows; reads nothing until it routes.
    #[must_use]
    pub fn new(storage: Storage, clients: AdapterCache) -> Self {
        Self {
            storage,
            clients,
            rows: OnceCell::new(),
        }
    }

    async fn rows(&self) -> Result<&[StoredRow], SearchServiceError> {
        self.rows
            .get_or_try_init(|| async {
                self.storage
                    .download_clients()
                    .enabled()
                    .await
                    .map(|records| {
                        records
                            .into_iter()
                            .map(|record| StoredRow {
                                record,
                                built: OnceLock::new(),
                            })
                            .collect()
                    })
                    .map_err(SearchServiceError::from)
            })
            .await
            .map(Vec::as_slice)
    }

    fn built<'row>(&self, row: &'row StoredRow) -> &'row Result<Arc<dyn DownloadClient>, RowFault> {
        row.built.get_or_init(|| {
            match adapters::cached_download_client(&self.clients, &row.record) {
                Ok(client) => Ok(client),
                Err(err) => {
                    tracing::warn!(
                        client = %row.record.name,
                        client_id = row.record.id,
                        error = %err,
                        "download routing: passing over a client that does not build"
                    );
                    Err(match err {
                        SearchServiceError::EgressBlocked(reason) => RowFault::Blocked(reason),
                        _ => RowFault::Unbuildable,
                    })
                }
            }
        })
    }

    // The failure is not kept (an error does not clone), so an unbuildable row
    // is built once more to answer it; a blocked one answers the verdict read.
    fn refusal(&self, lowest: &StoredRow) -> Result<RoutedClient, SearchServiceError> {
        if let Some(reason) = self
            .built(lowest)
            .as_ref()
            .err()
            .and_then(RowFault::block_reason)
        {
            return Err(SearchServiceError::EgressBlocked(reason.clone()));
        }
        adapters::cached_download_client(&self.clients, &lowest.record).map(|client| RoutedClient {
            id: lowest.record.id,
            client,
        })
    }

    /// The egress refusal of the lowest-id enabled row taking one of
    /// `transports` that the policy blocks, when no row taking any of them
    /// builds; `None` while one builds, or when none of them is blocked.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the client rows cannot be read.
    pub async fn egress_block_leaving_no_client(
        &self,
        transports: &[ReleaseUrlKind],
    ) -> Result<Option<String>, SearchServiceError> {
        self.rows().await.map(|rows| {
            let taking = || {
                rows.iter()
                    .filter(|row| row.record.kind.accepts_any(transports))
            };
            if taking().any(|row| self.built(row).is_ok()) {
                None
            } else {
                taking().find_map(|row| {
                    self.built(row)
                        .as_ref()
                        .err()
                        .and_then(RowFault::block_reason)
                        .cloned()
                })
            }
        })
    }
}

#[async_trait::async_trait]
impl ClientRouter for StoredClients {
    async fn route(&self, release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError> {
        let rows = self.rows().await?;
        if rows.is_empty() {
            return Err(SearchServiceError::NoDownloadClient);
        }
        let transport = ReleaseUrlKind::from(release_url);
        let mut capable = rows
            .iter()
            .filter(|row| row.record.kind.accepts_kind(transport));
        let lowest = capable.clone().next().ok_or_else(|| {
            SearchServiceError::NoCapableClient(unserviceable_release_message(release_url))
        })?;
        capable
            .find_map(|row| {
                self.built(row).as_ref().ok().map(|client| RoutedClient {
                    id: row.record.id,
                    client: Arc::clone(client),
                })
            })
            .map_or_else(|| self.refusal(lowest), Ok)
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
        self.rows().await.map(|rows| {
            rows.iter()
                .filter(|row| row.record.kind.accepts_kind(kind))
                .any(|row| self.built(row).is_ok())
        })
    }
}

/// The operator-actionable message when no enabled download client can service a
/// release's transport, naming the client kind the release needs.
#[must_use]
pub fn unserviceable_release_message(release_url: &ReleaseUrl) -> String {
    let needs = match release_url {
        ReleaseUrl::PeerFolder { .. } => {
            "a Soulseek peer-folder (slsk://) release needs an enabled Soulseek download client"
        }
        ReleaseUrl::Magnet(_) | ReleaseUrl::TorrentFile { .. } => {
            "a magnet / .torrent release needs an enabled qBittorrent download client"
        }
        ReleaseUrl::NzbFile { .. } => NZB_NEEDS_USENET_CLIENT,
    };
    format!("no enabled download client can service this release: {needs}")
}

#[cfg(test)]
mod tests;
