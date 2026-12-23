use std::collections::HashSet;
use std::sync::Arc;

use cider_download::{DownloadClient, DownloadHandle, QueueItem};
use cider_storage::Storage;

use crate::music::{DownloadKey, MusicCollaborators};

pub async fn current_holds<'h>(
    storage: &Storage,
    download_client_id: i64,
    holds: &'h [cider_storage::HeldDownload],
) -> HashSet<&'h str> {
    let mut current = HashSet::new();
    for hold in holds {
        let superseded = match storage
            .grab_history()
            .by_client_handle(download_client_id, &hold.external_id)
            .await
        {
            Ok(newest) => newest.is_some_and(|grab| grab.id != hold.grab_id),
            Err(err) => {
                tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not read the grab of a held download; keeping it until a later tick");
                continue;
            }
        };
        // A newer grab on the handle ends the hold and keeps the download, which
        // is judged for that grab instead.
        if !superseded {
            current.insert(hold.external_id.as_str());
            continue;
        }
        match storage
            .download_holds()
            .release(download_client_id, &hold.external_id)
            .await
        {
            Ok(()) => tracing::info!(
                external_id = %hold.external_id,
                "music import loop ended the hold of a download a newer grab claims",
            ),
            Err(err) => {
                tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not end the hold of a download a newer grab claims; trying again next tick");
            }
        }
    }
    current
}

pub async fn sweep_unlocked_held_download(
    collaborators: &Arc<MusicCollaborators>,
    download_client: &dyn DownloadClient,
    item: &QueueItem,
) {
    let lock = collaborators
        .download_locks
        .lock_for(DownloadKey::of_item(item));
    let Ok(_guard) = lock.try_lock() else {
        tracing::debug!(
            external_id = %item.handle.external_id,
            "music import loop left a held download a manual import is reading for the next tick",
        );
        return;
    };
    sweep_held_download(collaborators.storage(), download_client, &item.handle).await;
}

async fn sweep_held_download(
    storage: &Storage,
    download_client: &dyn DownloadClient,
    handle: &DownloadHandle,
) {
    let external_id = handle.external_id.as_str();
    if let Err(err) = cider_search::remove_from_client(storage, download_client, handle, true).await
    {
        tracing::warn!(external_id = %external_id, error = %err, "music import loop could not remove a held download; retrying next tick");
        return;
    }
    if let Err(err) = storage
        .download_holds()
        .release(handle.client_id.row(), external_id)
        .await
    {
        // Only logged: the removed download no longer reaches the loop.
        tracing::warn!(external_id = %external_id, error = %err, "music import loop removed a held download but could not end its hold");
    }
    tracing::info!(
        external_id = %external_id,
        "music import loop removed a held refused download with its files",
    );
}

pub async fn release_vanished_holds(
    storage: &Storage,
    download_client_id: i64,
    holds: &[cider_storage::HeldDownload],
    items: &[QueueItem],
) {
    let listed: HashSet<&str> = items
        .iter()
        .map(|item| item.handle.external_id.as_str())
        .collect();
    for hold in holds
        .iter()
        .filter(|hold| !listed.contains(hold.external_id.as_str()))
    {
        if let Err(err) = storage
            .download_holds()
            .release(download_client_id, &hold.external_id)
            .await
        {
            tracing::warn!(external_id = %hold.external_id, error = %err, "music import loop could not end the hold of a download no longer on its client");
        }
    }
}

#[cfg(test)]
mod test;
