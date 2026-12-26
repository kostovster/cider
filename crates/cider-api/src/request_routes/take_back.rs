//! What follows a request taken back once it is written: the record of what
//! left the library, and the downloads leaving their clients.

use cider_common::redact;
use cider_requests::UndoneRequest;
use cider_search::AdapterCache;
use cider_storage::{Storage, TakenBack, TitleChange};

/// Log what a request taken back changed in the library, and remove the
/// downloads it left from their clients, on a task of its own.
pub fn follow_up(
    storage: &Storage,
    clients: &AdapterCache,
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
            .0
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
    cider_search::remove_left_downloads(storage, clients, downloads);
}
