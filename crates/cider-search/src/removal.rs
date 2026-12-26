use std::collections::BTreeSet;
use std::path::PathBuf;

use cider_download::{DownloadClient, DownloadHandle, ProtectedPaths};
use cider_storage::{LeftDownload, LeftDownloads, Storage};
use tracing::Instrument as _;

use crate::client_cache::AdapterCache;
use crate::error::SearchServiceError;
use crate::service::SearchService;

/// Remove `handle`'s download from `client`, with its files when `delete_files`.
/// A finished job's completed output goes too, except in or around a library root
/// folder or cider's data directory.
///
/// # Errors
/// [`SearchServiceError::StillGrabbed`] while an open grab names the download,
/// else a failed read, a client failure or a refused delete. It is kept then.
pub async fn remove_from_client(
    storage: &Storage,
    client: &dyn DownloadClient,
    handle: &DownloadHandle,
    delete_files: bool,
) -> Result<(), SearchServiceError> {
    if still_grabbed(storage, handle).await? {
        return Err(SearchServiceError::StillGrabbed);
    }
    remove_on_request(storage, client, handle, delete_files).await
}

/// Remove `handle`'s download from `client` at the operator's request, with its
/// files when `delete_files`, also while a grab waits on it.
///
/// # Errors
/// [`SearchServiceError::StillGrabbed`] for a finished job whose completed
/// output still waits for its import, else a failed read, a client failure or a
/// refused delete. It is kept then.
pub async fn remove_on_request(
    storage: &Storage,
    client: &dyn DownloadClient,
    handle: &DownloadHandle,
    delete_files: bool,
) -> Result<(), SearchServiceError> {
    if delete_files {
        delete_finished_output(storage, client, handle).await?;
    }
    client
        .remove(handle, delete_files)
        .await
        .map_err(SearchServiceError::Download)
}

/// Remove each download of `left` from its client with its files, on a task of its
/// own, and log how each removal ended. One an open grab waits on stays.
pub fn remove_left_downloads(
    storage: &Storage,
    clients: &AdapterCache,
    LeftDownloads(left): LeftDownloads,
) {
    if !left.is_empty() {
        tokio::spawn(remove_each(storage.clone(), clients.clone(), left).in_current_span());
    }
}

async fn remove_each(storage: Storage, clients: AdapterCache, left: BTreeSet<LeftDownload>) {
    let service = SearchService::new(&storage, clients);
    for LeftDownload {
        download_client,
        external_id,
    } in left
    {
        match service
            .remove_on_client(download_client, &external_id, true)
            .await
        {
            Ok(()) => tracing::info!(
                download_client,
                external_id,
                "a download nobody waits for any more left its client with its files",
            ),
            Err(SearchServiceError::StillGrabbed) => tracing::info!(
                download_client,
                external_id,
                "a download stays on its client: another grab waits on it",
            ),
            Err(err) => tracing::warn!(
                download_client,
                external_id,
                error = %err,
                "a download nobody waits for any more could not be removed and stays on its client, remove it there by hand",
            ),
        }
    }
}

async fn delete_finished_output(
    storage: &Storage,
    client: &dyn DownloadClient,
    handle: &DownloadHandle,
) -> Result<(), SearchServiceError> {
    match client
        .finished_output(handle)
        .await
        .map_err(SearchServiceError::Download)?
    {
        None => Ok(()),
        Some(_output) if still_grabbed(storage, handle).await? => {
            Err(SearchServiceError::StillGrabbed)
        }
        Some(output) => output
            .delete(protected_paths(storage).await?)
            .await
            .map_err(SearchServiceError::Download),
    }
}

async fn still_grabbed(
    storage: &Storage,
    handle: &DownloadHandle,
) -> Result<bool, SearchServiceError> {
    // Any open grab on the pair counts, not only the newest grab on it.
    let client = handle.client_id.row();
    Ok(storage
        .grab_history()
        .open_grabs()
        .await?
        .iter()
        .any(|grab| {
            grab.download_client == client
                && grab.external_id.as_deref() == Some(handle.external_id.as_str())
        }))
}

async fn protected_paths(storage: &Storage) -> Result<ProtectedPaths, SearchServiceError> {
    let mut paths: Vec<PathBuf> = storage
        .root_folders()
        .list()
        .await?
        .into_iter()
        .map(|root| PathBuf::from(root.path))
        .collect();
    paths.push(storage.data_dir().to_owned());
    Ok(ProtectedPaths::new(paths))
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind};
    use cider_download::{DownloadClient, DownloadHandle};
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{LeftDownload, NewDownloadClient, NewGrab, PathMappingPair, Storage};
    use cider_test_support::FakeDownloadClient;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{remove_from_client, remove_on_request};
    use crate::error::SearchServiceError;
    use crate::{AdapterCache, cached_download_client};

    const JOB: &str = "9e42afd3-9e6e-4495-ac60-6aeeaa90f716";
    const COMPLETE_DIR: &str = "/complete";
    const JOB_FOLDER: &str = "cider/Cider.Album.2024.FLAC";

    struct FinishedJob {
        server: MockServer,
        complete: TempDir,
        folder: PathBuf,
    }

    impl FinishedJob {
        async fn listed() -> Self {
            let complete = TempDir::new().expect("complete dir");
            let folder = complete.path().join(JOB_FOLDER);
            std::fs::create_dir_all(&folder).expect("job folder");
            std::fs::write(folder.join("01 Track.flac"), b"track").expect("job file");
            let server = MockServer::start().await;
            let slot = json!({
                "nzo_id": JOB,
                "name": "Cider.Album.2024.FLAC",
                "category": "cider",
                "status": "Completed",
                "storage": format!("{COMPLETE_DIR}/{JOB_FOLDER}"),
                "bytes": 5,
                "fail_message": "",
            });
            for (params, body) in [
                (
                    vec![("mode", "history"), ("cat", "cider")],
                    json!({ "history": { "noofslots": 1, "slots": [slot] } }),
                ),
                (
                    vec![("mode", "fullstatus")],
                    json!({ "status": { "completedir": COMPLETE_DIR } }),
                ),
                (
                    vec![("mode", "queue"), ("name", "delete"), ("value", JOB)],
                    json!({ "status": true, "nzo_ids": [JOB] }),
                ),
                (
                    vec![("mode", "queue"), ("nzo_ids", JOB)],
                    json!({ "queue": { "slots": [] } }),
                ),
                (
                    vec![("mode", "history"), ("nzo_ids", JOB)],
                    json!({ "history": { "slots": [] } }),
                ),
            ] {
                answer(&server, &params, body).await;
            }
            Self {
                server,
                complete,
                folder,
            }
        }

        async fn client_row(&self, storage: &Storage, name: &str) -> i64 {
            storage
                .download_clients()
                .create(&NewDownloadClient {
                    auth_kind: DownloadClientAuthKind::ApiKey,
                    password: Some("sab-key".to_owned()),
                    path_mappings: vec![PathMappingPair {
                        remote: COMPLETE_DIR.to_owned(),
                        local: self.complete.path().to_string_lossy().into_owned(),
                    }],
                    ..test_util::new_download_client(
                        name,
                        DownloadClientKind::Sabnzbd,
                        &self.server.uri(),
                    )
                })
                .await
                .expect("create client")
                .id
        }
    }

    async fn answer(server: &MockServer, params: &[(&str, &str)], body: Value) {
        params
            .iter()
            .fold(Mock::given(method("GET")), |mock, (name, value)| {
                mock.and(query_param(*name, *value))
            })
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    // The client cider builds from stored row `id`, as every removal caller gets it.
    async fn stored_client(storage: &Storage, id: i64) -> Arc<dyn DownloadClient> {
        let record = storage
            .download_clients()
            .by_id(id)
            .await
            .expect("read client")
            .expect("the client row");
        cached_download_client(&AdapterCache::with_policy(EgressPolicy::new(true)), &record)
            .expect("the client builds")
    }

    async fn seed_open_grab(storage: &Storage, download_client: i64) {
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client,
                external_id: Some(JOB.to_owned()),
                ..test_util::new_grab(
                    &format!("rid-{download_client}"),
                    "Cider.Album.2024.FLAC",
                    100,
                )
            })
            .await
            .expect("seed grab");
    }

    async fn remove_job(
        storage: &Storage,
        client: &dyn DownloadClient,
    ) -> Result<(), SearchServiceError> {
        let handle = DownloadHandle {
            client_id: client.id(),
            external_id: JOB.to_owned(),
        };
        remove_from_client(storage, client, &handle, true).await
    }

    fn kept(folder: &Path) -> bool {
        folder.join("01 Track.flac").exists()
    }

    #[tokio::test]
    async fn a_finished_download_an_open_grab_waits_on_keeps_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let job = FinishedJob::listed().await;
        let id = job.client_row(&storage, "SABnzbd").await;
        seed_open_grab(&storage, id).await;

        let removed = remove_job(&storage, stored_client(&storage, id).await.as_ref()).await;

        assert!(
            matches!(removed, Err(SearchServiceError::StillGrabbed)) && kept(&job.folder),
            "the removal is refused and the finished output kept: {removed:?}",
        );
        storage.close().await;
    }

    // A fake that finishes nothing stands for every kind: nothing is asked of a
    // client whose download a grab waits on.
    #[tokio::test]
    async fn a_running_download_stays_until_no_open_grab_waits_on_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = FakeDownloadClient::new();
        client.add_completed(JOB, "a pack", PathBuf::from("/downloads/a pack"));
        let id = client.id().row();
        for release in ["first", "second"] {
            storage
                .grab_history()
                .insert(&NewGrab {
                    download_client: id,
                    external_id: Some(JOB.to_owned()),
                    ..test_util::new_grab(release, "a pack", 100)
                })
                .await
                .expect("a grab");
        }
        let grabs = storage.grab_history().open_grabs().await.expect("grabs");
        let mut kept = Vec::new();
        for grab in &grabs {
            storage
                .grab_history()
                .fail_by_id(grab.id, "ended", 200)
                .await
                .expect("the grab ends");
            let removed = remove_job(&storage, &client).await;
            kept.push((
                matches!(removed, Err(SearchServiceError::StillGrabbed)),
                client.queue().await.expect("the queue").len(),
            ));
        }

        assert_eq!(
            vec![(true, 1), (false, 0)],
            kept,
            "the download stays until its last open grab ended",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_operator_stops_a_running_download_and_never_a_finished_one_still_to_import() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let running = FakeDownloadClient::new();
        running.add_completed(JOB, "a pack", PathBuf::from("/downloads/a pack"));
        seed_open_grab(&storage, running.id().row()).await;
        let job = FinishedJob::listed().await;
        job.client_row(&storage, "a first client").await;
        let id = job.client_row(&storage, "SABnzbd").await;
        seed_open_grab(&storage, id).await;
        let finished = stored_client(&storage, id).await;
        let clients: [&dyn DownloadClient; 2] = [&running, finished.as_ref()];
        let mut answers = Vec::new();
        for client in clients {
            let handle = DownloadHandle {
                client_id: client.id(),
                external_id: JOB.to_owned(),
            };
            answers.push(remove_on_request(&storage, client, &handle, true).await);
        }

        assert!(
            matches!(
                answers.as_slice(),
                [Ok(()), Err(SearchServiceError::StillGrabbed)]
            ) && kept(&job.folder),
            "a running download is removed, a finished one kept for its import: {answers:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_finished_download_no_open_grab_waits_on_is_deleted_with_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let job = FinishedJob::listed().await;
        let id = job.client_row(&storage, "SABnzbd").await;

        let removed = remove_job(&storage, stored_client(&storage, id).await.as_ref()).await;

        assert!(
            removed.is_ok() && !job.folder.exists(),
            "the finished output is deleted and the job removed: {removed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_left_download_that_had_finished_leaves_with_its_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let job = FinishedJob::listed().await;
        let left = BTreeSet::from([LeftDownload {
            download_client: job.client_row(&storage, "SABnzbd").await,
            external_id: JOB.to_owned(),
        }]);
        let clients = AdapterCache::with_policy(EgressPolicy::new(true));

        super::remove_each(storage, clients, left).await;

        assert!(!job.folder.exists(), "the finished output goes too");
    }

    #[tokio::test]
    async fn an_open_grab_on_another_clients_download_of_that_id_keeps_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let job = FinishedJob::listed().await;
        let other = job.client_row(&storage, "other SABnzbd").await;
        let id = job.client_row(&storage, "SABnzbd").await;
        seed_open_grab(&storage, other).await;

        let removed = remove_job(&storage, stored_client(&storage, id).await.as_ref()).await;

        assert!(
            removed.is_ok() && !job.folder.exists(),
            "only an open grab on this client's download keeps its files: {removed:?}",
        );
        storage.close().await;
    }
}
