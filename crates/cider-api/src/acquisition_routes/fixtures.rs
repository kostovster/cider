#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::time::Duration;

use cider_core::{IndexerAuth, TrackerKind};
use cider_storage::test_util::{self, seed_title};
use cider_storage::{
    GrabTarget, Judge, NewBlocklistEntry, NewGrab, NewIndexer, ProbeReport, ProbeVerdict, Prober,
    SourceCause, Storage,
};

pub const HOUR: i64 = 3_600;

pub async fn grab(
    storage: &Storage,
    release_id: &str,
    target: GrabTarget,
    grabbed_at: i64,
    failure_reason: Option<&str>,
) -> i64 {
    seed_title(storage, target).await;
    let id = storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("tracker".to_owned()),
            media_target: Some(target),
            ..test_util::new_grab(release_id, &format!("{release_id}.1080p"), grabbed_at)
        })
        .await
        .expect("grab")
        .id;
    if let Some(reason) = failure_reason {
        storage
            .grab_history()
            .fail_by_id(id, reason, 1_000)
            .await
            .expect("retire grab");
    }
    id
}

pub async fn dead_post(storage: &Storage, target: GrabTarget, ended_at: i64) {
    const JOB: &str = "dead-job";
    let grabs = storage.grab_history();
    grabs
        .insert(&NewGrab {
            external_id: Some(JOB.to_owned()),
            media_target: Some(target),
            ..test_util::new_grab("rid-dead", "Dead.Post.1080p", ended_at)
        })
        .await
        .expect("grab");
    grabs
        .fail_asking_for_a_retry(1, JOB, "Aborted", ended_at)
        .await
        .expect("the dead post retires its grab");
}

pub async fn blocklist(storage: &Storage, release_id: &str, target: GrabTarget, at: i64) -> i64 {
    seed_title(storage, target).await;
    storage
        .blocklist()
        .insert(&NewBlocklistEntry {
            release_id: release_id.to_owned(),
            title: Some(format!("{release_id}.1080p")),
            target: Some(target),
            reason: "stalled".to_owned(),
            indexer: Some("tracker".to_owned()),
            blocklisted_at: at,
        })
        .await
        .expect("blocklist entry");
    storage
        .blocklist()
        .for_target(target.kind, target.id)
        .await
        .expect("read the entries back")
        .into_iter()
        .find(|entry| entry.release_id == release_id && entry.blocklisted_at == at)
        .expect("the entry just written")
        .id
}

pub async fn indexer(
    storage: &Storage,
    name: &str,
    kind: TrackerKind,
    enabled: bool,
    health: &str,
) -> i64 {
    let created = storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            enabled,
            priority: 1,
            ..test_util::new_indexer(name, kind, &format!("https://{name}.example"), &[])
        })
        .await
        .expect("indexer");
    let verdict = if health == "unhealthy" {
        ProbeVerdict::Failed {
            cause: SourceCause::Unreachable,
            reason: format!("{name} timed out"),
        }
    } else {
        ProbeVerdict::Passed { cache: None }
    };
    storage
        .sit_outs()
        .note_probe(&ProbeReport {
            indexer_id: created.id,
            probed_at: 9 * HOUR,
            by: Prober::Loop,
            judge: Judge::Probe,
            duration: Duration::from_secs(1),
            verdict,
        })
        .await
        .expect("health");
    created.id
}
