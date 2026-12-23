// Each seeded target gets an open, an imported and a retired grab plus one blocklist row, so one whole-value comparison covers every lifecycle state a delete meets, and a bystander target shows what it must leave alone.

use cider_core::{GrabStatus, GrabTargetKind};

use crate::repo::GrabTarget;
use crate::repo::blocklist::{BlocklistEntry, NewBlocklistEntry};
use crate::repo::grab_history::{GrabRecord, GrabbedBy, NewGrab};
use crate::storage::Storage;

use super::seed_title;

pub const TITLE_DELETED: &str = "its library title was deleted";

const STALLED: &str = "stalled: no download progress within the stall TTL";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabRows {
    pub grabs: Vec<GrabRecord>,
    pub blocklist: Vec<BlocklistEntry>,
}

pub async fn seed(storage: &Storage, targets: &[GrabTarget]) -> GrabRows {
    for (index, target) in (0_i64..).zip(targets) {
        seed_title(storage, *target).await;
        let label = format!("{}-{}", target.kind.as_str(), target.id);
        for (offset, status) in (0_i64..).zip([
            GrabStatus::Grabbed,
            GrabStatus::Imported,
            GrabStatus::Failed,
        ]) {
            let name = status.as_str();
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    release_id: format!("rid-{label}-{name}"),
                    title: format!("Release.{label}.{name}"),
                    indexer: Some("rutracker".to_owned()),
                    download_client: 1,
                    external_id: Some(format!("hash-{label}-{name}")),
                    target: None,
                    media_target: Some(*target),
                    by: GrabbedBy::Cider,
                    status: if matches!(status, GrabStatus::Failed) {
                        GrabStatus::Grabbed
                    } else {
                        status
                    },
                    grabbed_at: 100 + index * 10 + offset,
                })
                .await
                .expect("seed a grab");
            if matches!(status, GrabStatus::Failed) {
                storage
                    .grab_history()
                    .fail_by_id(grab.id, STALLED, 1_000)
                    .await
                    .expect("retire the seeded grab");
            }
        }
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: format!("rid-{label}-blocked"),
                title: Some(format!("Release.{label}.blocked")),
                target: Some(*target),
                reason: STALLED.to_owned(),
                indexer: None,
                blocklisted_at: 200 + index,
            })
            .await
            .expect("seed a blocklist row");
    }
    read_back(storage).await
}

pub fn after_delete(rows: GrabRows, doomed: &[GrabTarget]) -> GrabRows {
    let is_doomed = |target: Option<GrabTarget>| target.is_some_and(|t| doomed.contains(&t));
    GrabRows {
        grabs: rows
            .grabs
            .into_iter()
            .map(
                |grab| match (is_doomed(grab.media_target), grab.is_terminal()) {
                    (false, _) => grab,
                    (true, true) => GrabRecord {
                        media_target: None,
                        ..grab
                    },
                    (true, false) => GrabRecord {
                        media_target: None,
                        status: GrabStatus::Failed,
                        failure_reason: Some(TITLE_DELETED.to_owned()),
                        ..grab
                    },
                },
            )
            .collect(),
        blocklist: rows
            .blocklist
            .into_iter()
            .map(|entry| {
                if is_doomed(entry.target) {
                    BlocklistEntry {
                        target: None,
                        target_title: None,
                        target_artist: None,
                        ..entry
                    }
                } else {
                    entry
                }
            })
            .collect(),
    }
}

pub async fn read_back(storage: &Storage) -> GrabRows {
    let mut grabs = storage
        .grab_history()
        .list()
        .await
        .expect("grabs read back");
    grabs.sort_by_key(|grab| grab.id);
    let mut blocklist = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist reads back");
    blocklist.sort_by_key(|entry| entry.id);
    GrabRows { grabs, blocklist }
}

pub const fn target(kind: GrabTargetKind, id: i64) -> GrabTarget {
    GrabTarget { kind, id }
}

pub async fn arm_delete_fault(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER inject_delete_fault_{table} BEFORE DELETE ON {table} \
         BEGIN SELECT RAISE(ABORT, 'injected fault'); END"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the delete fault arms");
}

pub async fn clear_delete_fault(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER inject_delete_fault_{table}"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the delete fault clears");
}
