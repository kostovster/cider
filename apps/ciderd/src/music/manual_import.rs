use cider_api::music_routes::port::ManualImportDownload;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::{DownloadClient, DownloadClientExt as _, QueueItem, QueueState};
use cider_import::ImportError;
use cider_import::music::{
    self as music_import, DownloadFile, FileMapping, MappedFile, MappedImport, MappedOutcome,
};
use cider_storage::{GrabRecord, GrabTarget, Storage};
use futures_util::future::join_all;
use jiff::Timestamp;

use super::{DownloadKey, MusicCollaborators};
use crate::acquire::{EnabledClient, enabled_download_clients};

/// The downloads of album `album_id` a manual import can read, newest grab
/// first, across every enabled client. A client whose queue cannot be read
/// is skipped and logged, so one dead client hides only its own downloads.
pub async fn downloads(
    collaborators: &MusicCollaborators,
    album_id: i64,
) -> Result<Vec<ManualImportDownload>, ImportError> {
    let storage = collaborators.storage();
    if storage.albums().by_id(album_id).await?.is_none() {
        return Err(ImportError::AlbumNotFound { id: album_id });
    }
    let grabs = storage
        .grab_history()
        .for_target(GrabTargetKind::Album, album_id)
        .await?;
    let clients = enabled_download_clients(storage, &collaborators.adapter_cache).await?;
    let mut downloads: Vec<ManualImportDownload> = join_all(
        clients
            .iter()
            .filter(|enabled| grabs.iter().any(|grab| grab.download_client == enabled.id))
            .map(|enabled| on_client(enabled, &grabs)),
    )
    .await
    .into_iter()
    .flatten()
    .collect();
    downloads.sort_by_key(|download| {
        (
            std::cmp::Reverse(download.grabbed_at),
            std::cmp::Reverse(download.grab_id),
        )
    });
    Ok(downloads)
}

async fn on_client(enabled: &EnabledClient, grabs: &[GrabRecord]) -> Vec<ManualImportDownload> {
    match enabled.client.prompt_queue().await {
        Ok(queue) => {
            let readable = readable_downloads(enabled.id, &queue, grabs);
            with_files(enabled.client.as_ref(), readable).await
        }
        Err(err) => {
            tracing::warn!(client_id = enabled.id, error = %err, "manual import could not read a download client's queue; its downloads are not listed");
            Vec::new()
        }
    }
}

/// A completed download of an album grab its client lists, before its files
/// are walked.
#[derive(Debug)]
pub struct ReadableDownload<'queue> {
    /// The grab that brought it: the album's newest grab of the download.
    pub grab_id: i64,
    release_title: String,
    grabbed_at: i64,
    item: &'queue QueueItem,
}

/// The downloads `grabs` (an album's, newest first) brought that client
/// `client_id`'s queue `queue` lists as completed, one per download (its
/// newest grab).
pub fn readable_downloads<'queue>(
    client_id: i64,
    queue: &'queue [QueueItem],
    grabs: &[GrabRecord],
) -> Vec<ReadableDownload<'queue>> {
    let mut seen = std::collections::HashSet::new();
    let mut downloads = Vec::new();
    for grab in grabs
        .iter()
        .filter(|grab| grab.download_client == client_id)
    {
        let Some(external_id) = grab.external_id.as_deref() else {
            continue;
        };
        let Some(item) = queue.iter().find(|item| {
            item.handle.external_id == external_id
                && matches!(
                    item.state,
                    QueueState::Completed | QueueState::PartiallyCompleted { .. }
                )
        }) else {
            continue;
        };
        if !seen.insert(external_id) {
            continue;
        }
        downloads.push(ReadableDownload {
            grab_id: grab.id,
            release_title: grab.title.clone(),
            grabbed_at: grab.grabbed_at,
            item,
        });
    }
    downloads
}

// A download whose files cannot be walked is left off the list, logged at INFO.
async fn with_files(
    client: &dyn DownloadClient,
    readable: Vec<ReadableDownload<'_>>,
) -> Vec<ManualImportDownload> {
    let mut downloads = Vec::with_capacity(readable.len());
    for download in readable {
        match music_import::download_summary(client, download.item).await {
            Ok(summary) => downloads.push(ManualImportDownload {
                grab_id: download.grab_id,
                release_title: download.release_title,
                client: download.item.client.clone(),
                grabbed_at: download.grabbed_at,
                file_count: summary.file_count,
                size_bytes: summary.size_bytes,
            }),
            Err(err) => {
                tracing::info!(
                    grab_id = download.grab_id,
                    error = %err,
                    "manual import left out a download whose files could not be read",
                );
            }
        }
    }
    downloads
}

/// The audio files of the download grab `grab_id` of album `album_id` brought.
pub async fn files(
    collaborators: &MusicCollaborators,
    album_id: i64,
    grab_id: i64,
) -> Result<Vec<DownloadFile>, ImportError> {
    let (grab, download) = album_grab(collaborators.storage(), album_id, grab_id).await?;
    let client = grab_client(collaborators, &grab).await?;
    files_with_client(
        collaborators,
        client.as_ref(),
        album_id,
        download.external_id(),
    )
    .await
}

/// [`files`] against `client`, the seam the tests drive.
pub async fn files_with_client(
    collaborators: &MusicCollaborators,
    client: &dyn DownloadClient,
    album_id: i64,
    external_id: &str,
) -> Result<Vec<DownloadFile>, ImportError> {
    collaborators
        .import_pipeline()
        .download_files(client, external_id, album_id)
        .await
}

/// Import the files of grab `grab_id`'s download that `mappings` map onto
/// tracks of album `album_id`.
pub async fn import(
    collaborators: &MusicCollaborators,
    album_id: i64,
    grab_id: i64,
    mappings: &[FileMapping],
    now: Timestamp,
) -> Result<Vec<MappedFile>, ImportError> {
    let (grab, download) = album_grab(collaborators.storage(), album_id, grab_id).await?;
    let client = grab_client(collaborators, &grab).await?;
    import_with_client(
        collaborators,
        client.as_ref(),
        album_id,
        &grab,
        &download,
        mappings,
        now,
    )
    .await
}

/// [`import`] of album `album_id` against `client`, the seam the tests
/// drive. Holds the download's lock throughout, so the music import loop
/// leaves the download alone until the import and the grab's settlement are
/// done. Once a file landed, the grab settles as imported, even when a later
/// landing failed; that failure is then returned, the files before it landed
/// and recorded. The lock lives in the caller's future: a request dropped
/// mid-import (the client disconnected) releases it while a hardlink or copy
/// may still finish on the blocking pool, so a loop tick may retire or sweep
/// the download meanwhile.
pub async fn import_with_client(
    collaborators: &MusicCollaborators,
    client: &dyn DownloadClient,
    album_id: i64,
    grab: &GrabRecord,
    download: &DownloadKey,
    mappings: &[FileMapping],
    now: Timestamp,
) -> Result<Vec<MappedFile>, ImportError> {
    let lock = collaborators.download_locks.lock_for(download.clone());
    let _guard = lock.lock().await;
    // The grab is read again under the lock, since the loop may have retired it meanwhile.
    let (grab, _download) = album_grab(collaborators.storage(), album_id, grab.id).await?;
    let external_id = download.external_id();
    let MappedImport { files, failure } = collaborators
        .import_pipeline()
        .import_mapped(client, external_id, album_id, Some(grab.id), mappings, now)
        .await?;
    if files
        .iter()
        .any(|file| file.outcome == MappedOutcome::Imported)
    {
        settle_grab(collaborators.storage(), &grab, external_id, album_id, now).await;
    }
    failure.map_or(Ok(files), Err)
}

// Best-effort: a failure is logged, since the files already landed.
// Settle `grab` as the import loop finalizes a download it imported but without recording a matcher verdict (a mapping is the operator's, not the matcher's) and without removing the download (the operator may import more of it).
async fn settle_grab(
    storage: &Storage,
    grab: &GrabRecord,
    external_id: &str,
    album_id: i64,
    now: Timestamp,
) {
    if matches!(grab.status, GrabStatus::Grabbed) {
        super::import::record_album_gap_failures(storage, grab.download_client, external_id, now)
            .await;
    }
    if let Err(err) = storage
        .grab_history()
        .mark_imported_by_hand(grab.id, now.as_second())
        .await
    {
        tracing::warn!(grab_id = grab.id, error = %err, "manual import landed files but could not settle the grab as imported");
    }
    crate::acquire::auto_unmonitor::after_album_import(storage, album_id, now).await;
}

async fn album_grab(
    storage: &Storage,
    album_id: i64,
    grab_id: i64,
) -> Result<(GrabRecord, DownloadKey), ImportError> {
    if storage.albums().by_id(album_id).await?.is_none() {
        return Err(ImportError::AlbumNotFound { id: album_id });
    }
    let album_target = GrabTarget {
        kind: GrabTargetKind::Album,
        id: album_id,
    };
    storage
        .grab_history()
        .by_id(grab_id)
        .await?
        .filter(|grab| grab.media_target == Some(album_target))
        .and_then(|grab| DownloadKey::of_grab(&grab).map(|download| (grab, download)))
        .ok_or_else(|| ImportError::DownloadItemNotFound {
            external_id: format!("grab {grab_id}"),
        })
}

async fn grab_client(
    collaborators: &MusicCollaborators,
    grab: &GrabRecord,
) -> Result<std::sync::Arc<dyn DownloadClient>, ImportError> {
    enabled_download_clients(collaborators.storage(), &collaborators.adapter_cache)
        .await?
        .into_iter()
        .find(|enabled| enabled.id == grab.download_client)
        .map(|enabled| enabled.client)
        .ok_or_else(|| ImportError::DownloadItemNotFound {
            external_id: format!("grab {}", grab.id),
        })
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_api::music_routes::port::ManualImportDownload;
    use cider_download::DownloadClient as _;
    use cider_test_support::FakeDownloadClient;
    use tempfile::TempDir;

    use super::{ReadableDownload, with_files};

    #[tokio::test]
    async fn a_listed_download_counts_its_audio_files_and_one_that_cannot_be_read_is_left_out() {
        let downloads = TempDir::new().expect("download dir");
        let release = downloads.path().join("Animals");
        std::fs::create_dir_all(&release).expect("release dir");
        for (name, size) in [
            ("01 Pigs on the Wing 1.flac", 3),
            ("02 Dogs.flac", 5),
            ("cover.jpg", 7),
        ] {
            std::fs::write(release.join(name), vec![0_u8; size]).expect("file");
        }
        let client = FakeDownloadClient::new();
        client.add_completed("hash-read", "Animals", release);
        client.add_completed("hash-gone", "Gone", downloads.path().join("gone"));
        client.set_default_save_path(downloads.path().to_path_buf());
        let queue = client.queue().await.expect("queue");
        let readable = queue
            .iter()
            .zip(1..)
            .map(|(item, grab_id)| ReadableDownload {
                grab_id,
                release_title: item.name.clone(),
                grabbed_at: 1_000,
                item,
            })
            .collect();

        let listed = with_files(&client, readable).await;

        let read_grab = queue
            .iter()
            .position(|item| item.handle.external_id == "hash-read")
            .expect("the readable download is queued")
            + 1;
        assert_eq!(
            vec![ManualImportDownload {
                grab_id: i64::try_from(read_grab).expect("grab id"),
                release_title: "Animals".to_owned(),
                client: queue[read_grab - 1].client.clone(),
                grabbed_at: 1_000,
                file_count: 2,
                size_bytes: 8,
            }],
            listed,
            "a download is listed with its audio files' count and size; one whose files are gone \
             is left out",
        );
    }
}
