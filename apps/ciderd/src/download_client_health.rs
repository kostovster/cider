// This loop never dials: the reconcile loop retires every open grab absent from the live queue, so a second background dialer's transient failures would feed a destructive retirement path.

use cider_common::settings_validation::{DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy};
use cider_core::Health;
use cider_storage::{DownloadClientHealth, DownloadClientRecord, IndexerHealthSettings, Storage};
use jiff::Timestamp;

// Logged at tick end under the `ciderd` target so it is visible under the production default filter (`ciderd=info`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct BlockMetrics {
    // Enabled download clients whose stored URL was classified this tick.
    considered: usize,
    blocked: usize,
    // An unchanged verdict is left alone so `last_health_check_at` does not advance.
    recorded: usize,
    skipped_disabled: usize,
    // Per-client persistence failures (counted, never aborting the tick).
    errored: usize,
}

/// Run the download-client egress-verdict loop forever, on the shared health
/// cadence from the `indexer_health_settings` row.
///
/// `policy` is the process-wide egress cell: a flipped
/// `webhooks_settings.allow_private` reaches this loop on the next tick.
pub async fn run_egress_verdict_loop(storage: Storage, policy: EgressPolicy) {
    let (storage, policy) = (&storage, &policy);
    crate::reload::every(
        || crate::reload::indexer_health(storage),
        |settings: &IndexerHealthSettings| settings.health_reprobe_secs.duration(),
        (),
        move |_settings: IndexerHealthSettings, ()| async move {
            record_verdicts_once(storage, policy).await;
        },
    )
    .await;
}

// A per-client persistence failure is logged and counted; the loop continues so one bad row never wedges the tick.
async fn record_verdicts_once(storage: &Storage, policy: &EgressPolicy) -> BlockMetrics {
    let records = match storage.download_clients().list().await {
        Ok(records) => records,
        Err(err) => {
            tracing::warn!(error = %err, "download-client egress check could not list clients; retrying next tick");
            return BlockMetrics::default();
        }
    };

    let mut metrics = BlockMetrics::default();
    for record in records {
        if !record.enabled {
            metrics.skipped_disabled += 1;
            continue;
        }
        metrics.considered += 1;
        // A row the policy permits is left untouched: this loop dials nothing, so it has no evidence for a healthy verdict to record.
        let Some(reason) = policy.block_reason(&record.url, DOWNLOAD_CLIENT_URL_LABEL) else {
            continue;
        };
        metrics.blocked += 1;
        // Re-persisting an unchanged block every tick would advance
        // `last_health_check_at` forever, timestamping a check that contacted
        // nothing. The first block records the verdict; later ticks leave it.
        if blocked_verdict_already_stored(&record, &reason) {
            continue;
        }
        let health = DownloadClientHealth {
            checked_at: Timestamp::now().as_second(),
            health: Health::Unhealthy,
            last_error: Some(reason),
        };
        match storage
            .download_clients()
            .update_health(record.id, &health)
            .await
        {
            Ok(()) => metrics.recorded += 1,
            Err(err) => {
                tracing::warn!(download_client_id = record.id, error = %err, "download-client egress check could not persist verdict");
                metrics.errored += 1;
            }
        }
    }

    // One line per tick, not per row: a misconfigured client would otherwise
    // warn on every pass forever.
    if 0 < metrics.blocked {
        tracing::warn!(
            blocked = metrics.blocked,
            "download clients whose stored url is not a permitted egress target are marked \
             unhealthy and will not be dialled; fix the url or turn on Allow local-network \
             addresses in Settings → Network",
        );
    }

    tracing::info!(
        considered = metrics.considered,
        blocked = metrics.blocked,
        recorded = metrics.recorded,
        skipped_disabled = metrics.skipped_disabled,
        errored = metrics.errored,
        "download-client egress check tick complete",
    );
    metrics
}

fn blocked_verdict_already_stored(record: &DownloadClientRecord, reason: &str) -> bool {
    record.health == Some(Health::Unhealthy) && record.last_error.as_deref() == Some(reason)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, Health};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{DownloadClientHealth, NewDownloadClient};

    use super::{BlockMetrics, record_verdicts_once};

    fn new_client(name: &str, url: &str, enabled: bool) -> NewDownloadClient {
        NewDownloadClient {
            name: name.to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled,
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn records_the_egress_reason_on_a_private_client_and_leaves_a_permitted_one_alone() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let blocked = storage
            .download_clients()
            .create(&new_client("local qbit", "http://192.168.1.10:8080", true))
            .await
            .expect("create blocked");
        let permitted = storage
            .download_clients()
            .create(&new_client("hosted qbit", "https://qbit.example", true))
            .await
            .expect("create permitted");

        let metrics = record_verdicts_once(&storage, &EgressPolicy::new(false)).await;

        assert_eq!(
            BlockMetrics {
                considered: 2,
                blocked: 1,
                recorded: 1,
                skipped_disabled: 0,
                errored: 0,
            },
            metrics,
            "both enabled rows are classified; only the private one is blocked and recorded",
        );

        let blocked = storage
            .download_clients()
            .by_id(blocked.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(Some(Health::Unhealthy), blocked.health);
        assert_eq!(
            Some(
                "download-client url host must not be a loopback or private address unless \
                 Allow local-network addresses is turned on in Settings → Network"
                    .to_owned()
            ),
            blocked.last_error,
            "the row stores the egress guard's own wording, so Settings names the reason",
        );

        let permitted = storage
            .download_clients()
            .by_id(permitted.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(
            None, permitted.health,
            "a permitted client is left untouched — this loop dials nothing, so it has no \
             evidence for a healthy verdict",
        );
        assert_eq!(None, permitted.last_health_check_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_loopback_client_is_permitted_when_the_operator_opted_in() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = storage
            .download_clients()
            .create(&new_client("local qbit", "http://localhost:8082", true))
            .await
            .expect("create client");

        let metrics = record_verdicts_once(&storage, &EgressPolicy::new(true)).await;

        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 0,
                recorded: 0,
                skipped_disabled: 0,
                errored: 0,
            },
            metrics,
            "the opt-in permits loopback, so nothing is blocked or recorded",
        );
        let client = storage
            .download_clients()
            .by_id(client.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(None, client.health);
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unchanged_block_is_not_restamped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = storage
            .download_clients()
            .create(&new_client("local qbit", "http://10.0.0.5:8080", true))
            .await
            .expect("create client");

        let first = record_verdicts_once(&storage, &EgressPolicy::new(false)).await;
        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 1,
                recorded: 1,
                skipped_disabled: 0,
                errored: 0,
            },
            first,
            "the first tick records the verdict",
        );
        let after_first = storage
            .download_clients()
            .by_id(client.id)
            .await
            .expect("by_id")
            .expect("some");

        let second = record_verdicts_once(&storage, &EgressPolicy::new(false)).await;

        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 1,
                recorded: 0,
                skipped_disabled: 0,
                errored: 0,
            },
            second,
            "the row is still blocked but the unchanged verdict is not re-written, so              last_health_check_at cannot advance",
        );
        let after_second = storage
            .download_clients()
            .by_id(client.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(
            after_first.last_health_check_at,
            after_second.last_health_check_at,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_flipped_opt_in_reaches_the_very_next_tick() {
        // The loop holds the process-wide cell, not a boot copy, so a
        // `PUT /api/webhooks-settings` lands on the next tick — no respawn.
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .download_clients()
            .create(&new_client("lan qbit", "http://10.0.0.5:8080", true))
            .await
            .expect("create client");
        let policy = EgressPolicy::new(false);

        let before = record_verdicts_once(&storage, &policy).await;
        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 1,
                recorded: 1,
                skipped_disabled: 0,
                errored: 0,
            },
            before,
            "the LAN row is refused and its reason recorded before the opt-in",
        );

        policy.set_allow_private(true);

        let after = record_verdicts_once(&storage, &policy).await;
        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 0,
                recorded: 0,
                skipped_disabled: 0,
                errored: 0,
            },
            after,
            "the same loop must honour the new opt-in on its very next tick",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_disabled_client_is_skipped_without_a_verdict() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = storage
            .download_clients()
            .create(&new_client(
                "retired qbit",
                "http://192.168.1.10:8080",
                false,
            ))
            .await
            .expect("create client");

        let metrics = record_verdicts_once(&storage, &EgressPolicy::new(false)).await;

        assert_eq!(
            BlockMetrics {
                considered: 0,
                blocked: 0,
                recorded: 0,
                skipped_disabled: 1,
                errored: 0,
            },
            metrics,
            "a disabled row is skipped before classification, so it is never blocked",
        );
        let client = storage
            .download_clients()
            .by_id(client.id)
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(None, client.health);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_stale_block_from_another_policy_is_replaced_not_left() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = storage
            .download_clients()
            .create(&new_client("local qbit", "http://192.168.1.10:8080", true))
            .await
            .expect("create client");
        storage
            .download_clients()
            .update_health(
                client.id,
                &DownloadClientHealth {
                    checked_at: 10,
                    health: Health::Unhealthy,
                    last_error: Some("connection refused".to_owned()),
                },
            )
            .await
            .expect("seed a dial-derived verdict");

        let metrics = record_verdicts_once(&storage, &EgressPolicy::new(false)).await;

        assert_eq!(
            BlockMetrics {
                considered: 1,
                blocked: 1,
                recorded: 1,
                skipped_disabled: 0,
                errored: 0,
            },
            metrics,
            "a differently-worded stored verdict is replaced by the egress reason",
        );
        let client = storage
            .download_clients()
            .by_id(client.id)
            .await
            .expect("by_id")
            .expect("some");
        assert!(
            client
                .last_error
                .as_deref()
                .is_some_and(|error| error.starts_with("download-client url")),
            "the stored reason names the egress guard, got {:?}",
            client.last_error,
        );
        storage.close().await;
    }
}
