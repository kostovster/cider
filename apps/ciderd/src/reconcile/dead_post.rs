#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{EpisodeHistoryKind, GrabStatus};
use cider_search::AdapterCache;
use cider_storage::{GrabTarget, GrabbedBy, NewEpisodeHistory, NewGrab, Storage};
use cider_test_support::mocks::{sabnzbd_capture, sabnzbd_client_row, sabnzbd_mock_serving};
use jiff::Timestamp;
use serde_json::json;
use wiremock::MockServer;

use crate::acquire::SearchWakes;

use super::{MissingSince, ReconcileConfig, reconcile_tick};

const JOBS: usize = 8;

/// A SABnzbd whose history lists jobs it aborted because their post is
/// incomplete on the provider.
pub struct DeadPosts {
    client: i64,
    wakes: SearchWakes,
    _server: MockServer,
}

impl DeadPosts {
    pub async fn serve(storage: &Storage) -> Self {
        let mut history = sabnzbd_capture("history-failed.json");
        let failed = history["history"]["slots"][0].clone();
        let slots: Vec<serde_json::Value> = (0..JOBS)
            .map(|job| {
                let mut slot = failed.clone();
                slot["nzo_id"] = json!(handle(job));
                slot["fail_message"] =
                    json!("Aborted, cannot be completed - https://sabnzbd.org/not-complete");
                slot
            })
            .collect();
        history["history"]["noofslots"] = json!(slots.len());
        history["history"]["slots"] = json!(slots);
        let server = sabnzbd_mock_serving(sabnzbd_capture("queue-empty.json"), history).await;
        let client = storage
            .download_clients()
            .create(&sabnzbd_client_row(&server, Path::new("/srv/downloads")))
            .await
            .expect("store the SABnzbd client")
            .id;
        Self {
            client,
            wakes: SearchWakes::default(),
            _server: server,
        }
    }

    pub const fn wakes(&self) -> &SearchWakes {
        &self.wakes
    }

    /// Grab job number `job` for `target`, covering `episodes`, then run one
    /// reconcile tick over it; the grab's row id.
    pub async fn retire(
        &self,
        storage: &Storage,
        job: usize,
        target: GrabTarget,
        episodes: &[i64],
    ) -> i64 {
        assert!(job < JOBS, "the history lists {JOBS} jobs");
        let now = Timestamp::now();
        let title = format!("Dead.Post.{job}.1080p.WEB-DL");
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id(job),
                title: title.clone(),
                indexer: None,
                download_client: self.client,
                external_id: Some(handle(job)),
                target: None,
                media_target: Some(target),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: now.as_second(),
            })
            .await
            .expect("the grab of a dead post");
        for episode_id in episodes {
            storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id: *episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: Some(title.clone()),
                    quality: None,
                    error: None,
                    grab_id: Some(grab.id),
                    created_at: now,
                })
                .await
                .expect("the grab's coverage");
        }
        reconcile_tick(
            storage,
            &AdapterCache::with_policy(EgressPolicy::new(true)),
            &ReconcileConfig {
                stall_ttl_secs: 3_600,
                removal_grace_secs: 3_600,
                soulseek_removal_grace_secs: 21_600,
                remove_failed_from_client: true,
            },
            now.as_second(),
            &mut MissingSince::default(),
            &self.wakes,
        )
        .await;
        let status = storage
            .grab_history()
            .by_id(grab.id)
            .await
            .expect("grab lookup")
            .expect("the grab row")
            .status;
        assert_eq!(GrabStatus::Failed, status, "the tick retires the grab");
        grab.id
    }
}

/// The release id of the grab of job number `job`.
pub fn release_id(job: usize) -> String {
    format!("rid-dead-{job}")
}

fn handle(job: usize) -> String {
    format!("01ddceb5-8866-4b6a-8ea5-fbb2d796aa{job:02}")
}
