//! Whether imports from each enabled download client into each root folder
//! hard-link or copy. The copy fallback's per-file `WARN` rotates out of a
//! capped container log within minutes, so a deployment can copy every import
//! for months unnoticed; this check states it once per pair, for Home.

use std::future::Future;
use std::path::Path;

use cider_api::{HardlinkCheck, HardlinkVerdict, Hardlinks};
use cider_core::RootFolder;
use cider_import::{HardlinkProbe, probe_hardlink};
use cider_search::AdapterCache;
use cider_storage::Storage;

/// Check every pair at boot, then again on each request, for as long as ciderd
/// runs.
pub async fn run(storage: Storage, adapter_cache: AdapterCache, hardlinks: Hardlinks) {
    serve(&hardlinks, || check_all(&storage, &adapter_cache)).await;
}

// Record a round of checks, then wait for the next request; requests made while
// a round runs collapse into the one after it.
async fn serve<F, Fut>(hardlinks: &Hardlinks, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Vec<HardlinkCheck>>,
{
    loop {
        hardlinks.record(check().await);
        hardlinks.check_requested().await;
    }
}

// One round over every enabled client and every root folder. A storage read that
// fails leaves the round empty, logged; the next request checks again.
async fn check_all(storage: &Storage, adapter_cache: &AdapterCache) -> Vec<HardlinkCheck> {
    let roots = match storage.root_folders().list().await {
        Ok(roots) => roots,
        Err(err) => {
            tracing::info!(error = %err, "hardlink check: could not read root folders; skipping");
            return Vec::new();
        }
    };
    let clients = match crate::acquire::enabled_download_clients(storage, adapter_cache).await {
        Ok(clients) => clients,
        Err(err) => {
            tracing::info!(error = %err, "hardlink check: could not build the download clients; skipping");
            return Vec::new();
        }
    };
    let mut checks = Vec::new();
    for crate::acquire::EnabledClient { client, .. } in &clients {
        let downloads = client.default_save_path().await.map_err(|err| {
            tracing::info!(
                client = client.name(),
                error = %err,
                "hardlink check: the download client's downloads folder is unknown",
            );
            format!("cider could not read the client's downloads folder: {err}")
        });
        let downloads = downloads.as_deref().map_err(String::as_str);
        checks.extend(check_client(client.name(), downloads, &roots).await);
    }
    checks
}

async fn check_client(
    client: &str,
    downloads: Result<&Path, &str>,
    roots: &[RootFolder],
) -> Vec<HardlinkCheck> {
    let mut checks = Vec::with_capacity(roots.len());
    for root in roots {
        let verdict = match downloads {
            Ok(downloads) => check_pair(client, downloads, root).await,
            Err(reason) => HardlinkVerdict::Untested {
                reason: reason.to_owned(),
            },
        };
        checks.push(HardlinkCheck {
            client: client.to_owned(),
            root_folder_id: root.id,
            root: root.path.clone(),
            downloads: downloads
                .ok()
                .map(|downloads| downloads.display().to_string()),
            verdict,
        });
    }
    checks
}

async fn check_pair(client: &str, downloads: &Path, root: &RootFolder) -> HardlinkVerdict {
    match probe_hardlink(downloads, Path::new(&root.path)).await {
        HardlinkProbe::Linked => {
            tracing::debug!(
                client,
                downloads = %downloads.display(),
                root_folder = root.path.as_str(),
                "hardlink check: imports hard-link into this root folder",
            );
            HardlinkVerdict::Linked
        }
        HardlinkProbe::CrossDevice => {
            tracing::warn!(
                client,
                downloads = %downloads.display(),
                root_folder = root.path.as_str(),
                media_type = root.media_type.as_str(),
                "hardlink imports UNAVAILABLE for this library root: a real hard-link from the downloads dir was refused cross-device (EXDEV), so every import here COPIES — 2x disk, no hardlink dedup. The downloads dir and this root are on different mounts (bind mounts of one filesystem still count). Co-locate both under ONE parent bind mount to restore hardlinks. A cross-filesystem music root cannot be fixed by remounting and copies by design. The volumes section of docker-compose.example.yml explains the one-mount layout.",
            );
            HardlinkVerdict::Copies
        }
        HardlinkProbe::Unavailable { reason } => {
            tracing::info!(
                client,
                downloads = %downloads.display(),
                root_folder = root.path.as_str(),
                reason = %reason,
                "hardlink check: could not test this root folder",
            );
            HardlinkVerdict::Untested { reason }
        }
    }
}

#[cfg(test)]
mod test {
    use jiff::Timestamp;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use cider_api::{HardlinkCheck, HardlinkVerdict, Hardlinks};
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, MediaType, RootFolder};
    use cider_search::AdapterCache;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewDownloadClient, NewRootFolder};
    use tempfile::TempDir;

    use super::{check_all, check_client, serve};

    fn root(id: i64, path: &std::path::Path) -> RootFolder {
        RootFolder {
            id,
            path: path.to_string_lossy().into_owned(),
            media_type: MediaType::Music,
            created_at: Timestamp::from_second(1).expect("time"),
            copies_accepted_at: None,
        }
    }

    fn summary(check: &HardlinkCheck) -> (&str, i64, Option<&str>, &'static str) {
        let verdict = match check.verdict {
            HardlinkVerdict::Linked => "linked",
            HardlinkVerdict::Copies => "copies",
            HardlinkVerdict::Untested { .. } => "untested",
        };
        (
            check.client.as_str(),
            check.root_folder_id,
            check.downloads.as_deref(),
            verdict,
        )
    }

    // An slskd row answers its downloads folder from the row itself, so a round
    // over it dials nothing.
    fn slskd_row(name: &str, downloads: &std::path::Path, enabled: bool) -> NewDownloadClient {
        NewDownloadClient {
            name: name.to_owned(),
            kind: DownloadClientKind::Soulseek,
            url: "http://127.0.0.1:5030".to_owned(),
            auth_kind: DownloadClientAuthKind::ApiKey,
            username: None,
            password: Some("slskd-key".to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: Some(downloads.to_string_lossy().into_owned()),
            enabled,
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn a_round_checks_each_enabled_client_under_its_stored_name() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let dir = TempDir::new().expect("tempdir");
        let downloads = dir.path().join("downloads");
        let library = dir.path().join("library");
        std::fs::create_dir_all(&downloads).expect("mkdir");
        std::fs::create_dir_all(&library).expect("mkdir");
        for (name, enabled) in [
            ("slskd one", true),
            ("slskd off", false),
            ("slskd two", true),
        ] {
            storage
                .download_clients()
                .create(&slskd_row(name, &downloads, enabled))
                .await
                .expect("create client");
        }
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: library.to_string_lossy().into_owned(),
                media_type: MediaType::Music,
                created_at: Timestamp::from_second(1).expect("time"),
            })
            .await
            .expect("create root folder");

        let checks = check_all(
            &storage,
            &AdapterCache::with_policy(EgressPolicy::new(true)),
        )
        .await;
        let shown = downloads.to_string_lossy().into_owned();

        assert_eq!(
            vec![
                ("slskd one", root.id, Some(shown.as_str()), "linked"),
                ("slskd two", root.id, Some(shown.as_str()), "linked"),
            ],
            checks.iter().map(summary).collect::<Vec<_>>(),
            "each enabled client's downloads folder is checked against the root folder under \
             the client's stored name, and a disabled client is not checked",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn each_root_gets_a_verdict_for_the_clients_downloads_folder() {
        let dir = TempDir::new().expect("tempdir");
        let downloads = dir.path().join("downloads");
        let library = dir.path().join("library");
        std::fs::create_dir_all(&downloads).expect("mkdir");
        std::fs::create_dir_all(&library).expect("mkdir");
        let roots = [root(1, &library), root(2, &dir.path().join("not-mounted"))];

        let known = check_client("slskd", Ok(&downloads), &roots).await;
        let unknown = check_client("qBittorrent", Err("no answer"), &roots[..1]).await;
        let shown = downloads.to_string_lossy().into_owned();

        assert_eq!(
            (
                vec![
                    ("slskd", 1, Some(shown.as_str()), "linked"),
                    ("slskd", 2, Some(shown.as_str()), "untested"),
                ],
                vec![HardlinkCheck {
                    client: "qBittorrent".to_owned(),
                    root_folder_id: 1,
                    root: library.to_string_lossy().into_owned(),
                    downloads: None,
                    verdict: HardlinkVerdict::Untested {
                        reason: "no answer".to_owned(),
                    },
                }],
            ),
            (known.iter().map(summary).collect::<Vec<_>>(), unknown),
            "a root on the downloads folder's filesystem links, one that is not there is \
             untested, and a client whose downloads folder is unknown leaves every root untested",
        );
    }

    #[tokio::test]
    async fn a_request_checks_every_pair_again() {
        let hardlinks = Hardlinks::default();
        let rounds = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&rounds);
        let serving = tokio::spawn({
            let hardlinks = hardlinks.clone();
            async move {
                serve(&hardlinks, || {
                    let round = counted.fetch_add(1, Ordering::SeqCst);
                    async move {
                        vec![HardlinkCheck {
                            client: "slskd".to_owned(),
                            root_folder_id: 1,
                            root: "/music".to_owned(),
                            downloads: Some("/downloads".to_owned()),
                            verdict: if round == 0 {
                                HardlinkVerdict::Linked
                            } else {
                                HardlinkVerdict::Copies
                            },
                        }]
                    }
                })
                .await;
            }
        });
        wait_for(|| rounds.load(Ordering::SeqCst) == 1).await;
        let at_boot = hardlinks.checks();

        hardlinks.request_check();
        wait_for(|| {
            hardlinks
                .checks()
                .first()
                .map(|check| check.verdict.clone())
                == Some(HardlinkVerdict::Copies)
        })
        .await;
        serving.abort();

        assert_eq!(
            (vec![HardlinkVerdict::Linked], 2),
            (
                at_boot
                    .into_iter()
                    .map(|check| check.verdict)
                    .collect::<Vec<_>>(),
                rounds.load(Ordering::SeqCst),
            ),
            "the checks run once at start and once more for the request, and the newest \
             round is kept",
        );
    }

    async fn wait_for<F>(done: F)
    where
        F: Fn() -> bool + Send + Sync,
    {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the condition holds in time");
    }
}
