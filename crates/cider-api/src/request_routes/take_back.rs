//! What follows a request taken back once it is written: the record of what
//! left the library, and the downloads leaving their clients.

use cider_common::redact;
use cider_requests::UndoneRequest;
use cider_search::{AdapterCache, SearchService, SearchServiceError};
use cider_storage::Storage;
use cider_storage::repo::{LeftDownload, TakenBack, TitleChange};
use tracing::Instrument as _;

/// Log what a request taken back changed in the library, and remove the
/// downloads it left from their clients, on a task of its own.
pub fn follow_up(
    storage: Storage,
    clients: AdapterCache,
    UndoneRequest {
        request,
        undone: TakenBack { title, downloads },
    }: UndoneRequest,
) {
    if let Some(change) = title {
        let (library, library_id) = match change {
            TitleChange::Removed(id) => ("removed", id),
            TitleChange::Stopped(id) => ("kept", id),
        };
        let handles: Vec<&str> = downloads
            .iter()
            .map(|download| download.external_id.as_str())
            .collect();
        tracing::info!(
            request_id = request.id,
            requester_id = request.requester_id,
            title = %redact::log_excerpt(&request.target_title),
            media = %request.target.media_type(),
            library_id,
            library,
            downloads = ?handles,
            "a requester took an approved request back; its downloads leave their clients with their files",
        );
    }
    if !downloads.is_empty() {
        tokio::spawn(remove_downloads(storage, clients, downloads).in_current_span());
    }
}

async fn remove_downloads(storage: Storage, clients: AdapterCache, downloads: Vec<LeftDownload>) {
    let service = SearchService::new(&storage, clients);
    for LeftDownload {
        download_client,
        external_id,
    } in downloads
    {
        match service
            .remove_on_client(download_client, &external_id, true)
            .await
        {
            Ok(()) => {}
            Err(SearchServiceError::StillGrabbed) => tracing::info!(
                download_client,
                external_id,
                "a request taken back leaves its download on the client: another grab waits on it",
            ),
            Err(err) => tracing::warn!(
                download_client,
                external_id,
                error = %err,
                "a request taken back retired its open grab; the download stays on its client, remove it there by hand",
            ),
        }
    }
}
