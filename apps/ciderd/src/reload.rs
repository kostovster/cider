//! Runtime re-read of loop cadences and reconcile policy for the hot-reload
//! background loops.
//!
//! Every loop that owns a cadence or policy re-reads its settings row at the top of each cycle
//! through the helpers here, so an edit through the `/api/*-settings` surface applies without a restart.

use jiff::SignedDuration;
use std::time::Duration;

use cider_storage::{
    IndexerHealthSettings, ReconcileSettings, Storage, StorageError, WebhooksSettings,
};
use tokio::sync::Notify;

// Long enough that a transient DB error neither wedges a loop nor busy-spins it.
const READ_FAIL_BACKOFF: Duration = Duration::from_mins(1);

/// Run `tick` forever on the settings `read` returns, then sleep the `period`
/// of that read; a failed read waits a minute and reads again.
/// Each tick takes the state the one before it returned, the first `state`.
pub async fn every<S, C, R, ReadFut, P, T, TickFut>(read: R, period: P, state: C, tick: T)
where
    R: FnMut() -> ReadFut,
    ReadFut: Future<Output = Option<S>>,
    P: FnMut(&S) -> Duration,
    T: FnMut(S, C) -> TickFut,
    TickFut: Future<Output = C>,
{
    forever(read, period, tokio::time::sleep, state, tick).await;
}

/// Run `tick` forever on the settings `read` returns, then wait the `period`
/// of that read or until `wake` is notified, whichever comes first; a
/// notification while a tick runs gives one more tick right after it.
/// A failed read waits a minute and reads again.
/// Each tick takes the state the one before it returned, the first `state`.
pub async fn every_or_woken<S, C, R, ReadFut, P, T, TickFut>(
    read: R,
    period: P,
    wake: &Notify,
    state: C,
    tick: T,
) where
    R: FnMut() -> ReadFut,
    ReadFut: Future<Output = Option<S>>,
    P: FnMut(&S) -> Duration,
    T: FnMut(S, C) -> TickFut,
    TickFut: Future<Output = C>,
{
    forever(
        read,
        period,
        |pause| async move {
            // A notification and the period running out both end the pause.
            tokio::time::timeout(pause, wake.notified())
                .await
                .unwrap_or_default();
        },
        state,
        tick,
    )
    .await;
}

async fn forever<S, C, R, ReadFut, P, W, WaitFut, T, TickFut>(
    mut read: R,
    mut period: P,
    mut wait: W,
    mut state: C,
    mut tick: T,
) where
    R: FnMut() -> ReadFut,
    ReadFut: Future<Output = Option<S>>,
    P: FnMut(&S) -> Duration,
    W: FnMut(Duration) -> WaitFut,
    WaitFut: Future<Output = ()>,
    T: FnMut(S, C) -> TickFut,
    TickFut: Future<Output = C>,
{
    loop {
        match read().await {
            Some(settings) => {
                let pause = period(&settings);
                state = tick(settings, state).await;
                wait(pause).await;
            }
            None => tokio::time::sleep(READ_FAIL_BACKOFF).await,
        }
    }
}

/// A stored seconds count as a `SignedDuration` for the per-tick window params
/// (per-series RSS re-search floor, episode-sync horizon).
#[must_use]
pub fn window(secs: i64) -> SignedDuration {
    SignedDuration::from_secs(secs)
}

/// Read the webhook cadence row, logging and returning `None` on a read failure.
pub async fn webhooks(storage: &Storage) -> Option<WebhooksSettings> {
    read(
        storage.webhooks_settings().get(),
        "webhooks-settings read failed; backing off before retry",
    )
    .await
}

/// Read the reconcile policy row, logging and returning `None` on a read failure.
pub async fn reconcile(storage: &Storage) -> Option<ReconcileSettings> {
    read(
        storage.reconcile_settings().get(),
        "reconcile-settings read failed; backing off before retry",
    )
    .await
}

/// Read the indexer-health cadence row, logging and returning `None` on failure.
pub async fn indexer_health(storage: &Storage) -> Option<IndexerHealthSettings> {
    read(
        storage.indexer_health_settings().get(),
        "indexer-health-settings read failed; backing off before retry",
    )
    .await
}

async fn read<T>(
    settings: impl Future<Output = Result<T, StorageError>>,
    failed: &'static str,
) -> Option<T> {
    settings
        .await
        .inspect_err(|err| tracing::warn!(error = %err, "{failed}"))
        .ok()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::sync::Arc;
    use std::time::Duration;

    use cider_common::cadence::{self, Cadence};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{
        IndexerHealthSettingsUpdate, ReconcileSettingsUpdate, WebhooksSettingsUpdate,
    };
    use tokio::sync::Notify;
    use tokio::time::Instant;

    use super::{READ_FAIL_BACKOFF, every, every_or_woken, indexer_health, reconcile, webhooks};

    const WOKEN_PERIOD: Duration = Duration::from_mins(15);

    // One tick as `ticks` saw it.
    #[derive(Debug, PartialEq, Eq)]
    struct Tick {
        at_secs: u64,
        period_secs: u64,
        taken: u32,
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_read_waits_the_backoff_then_the_next_good_read_ticks() {
        let backoff = READ_FAIL_BACKOFF.as_secs();
        assert_eq!(
            vec![
                Tick {
                    at_secs: backoff,
                    period_secs: 5,
                    taken: 0
                },
                Tick {
                    at_secs: backoff + 5,
                    period_secs: 5,
                    taken: 1
                },
            ],
            ticks(&[None, Some(5)], READ_FAIL_BACKOFF + Duration::from_secs(8)).await,
            "no tick runs on a failed read; the read after the backoff ticks",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn each_tick_sleeps_the_period_its_own_read_gave() {
        let at_and_period: Vec<(u64, u64)> =
            ticks(&[Some(5), Some(7), Some(3)], Duration::from_secs(17))
                .await
                .into_iter()
                .map(|tick| (tick.at_secs, tick.period_secs))
                .collect();
        assert_eq!(
            vec![(0, 5), (5, 7), (12, 3), (15, 3)],
            at_and_period,
            "a cadence change applies from the read that sees it",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_tick_takes_the_state_the_tick_before_it_returned() {
        let taken: Vec<u32> = ticks(&[Some(1)], Duration::from_millis(3_500))
            .await
            .into_iter()
            .map(|tick| tick.taken)
            .collect();
        assert_eq!(vec![0, 1, 2, 3], taken, "each tick counts on from the last");
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_runs_the_next_tick_before_the_period_ends() {
        let wake = Notify::new();
        let at_secs = woken_tick_times(&wake, Duration::from_secs(1_000), |taken| {
            if taken == 0 {
                wake.notify_one();
                wake.notify_one();
            }
        })
        .await;
        assert_eq!(
            vec![0, 0, 900],
            at_secs,
            "wakes while a tick runs give one more tick right after it, then the period runs",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_in_the_pause_ends_it_and_the_next_period_counts_from_that_tick() {
        let wake = Arc::new(Notify::new());
        let waker = Arc::clone(&wake);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(100)).await;
            waker.notify_one();
        });
        assert_eq!(
            vec![0, 100, 1_000],
            woken_tick_times(&wake, Duration::from_mins(25), |_taken| ()).await,
            "the wake at 100 s ticks then, and the next pause is a whole period from it",
        );
    }
    // The acceptance property: a loop that reads its cadence through these
    // helpers observes a PUT-changed cadence on the very next cycle, with no
    // restart — the write is visible to the next `webhooks()` read.
    #[tokio::test]
    async fn webhooks_cadence_change_is_observed_on_the_next_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let before = webhooks(&storage).await.expect("seeded row reads");
        assert_eq!(900, before.rss_sync_secs.secs(), "seeded default");
        storage
            .webhooks_settings()
            .put(
                &WebhooksSettingsUpdate {
                    workers: before.workers,
                    allow_private: before.allow_private,
                    import_poll_secs: before.import_poll_secs,
                    rss_sync_secs: request(120, cadence::RSS_SYNC),
                    rss_min_recheck_secs: before.rss_min_recheck_secs,
                    episode_sync_horizon_secs: before.episode_sync_horizon_secs,
                },
                1,
            )
            .await
            .expect("put");
        let after = webhooks(&storage).await.expect("row reads");
        assert_eq!(
            120,
            after.rss_sync_secs.secs(),
            "the next re-read sees the new cadence without a restart",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn reconcile_cadence_and_enabled_change_is_observed_on_the_next_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let before = reconcile(&storage).await.expect("seeded row reads");
        storage
            .reconcile_settings()
            .put(
                &ReconcileSettingsUpdate {
                    reconcile_enabled: !before.reconcile_enabled,
                    reconcile_interval_secs: request(11, cadence::RECONCILE_INTERVAL),
                    stall_ttl_secs: before.stall_ttl_secs,
                    removal_grace_secs: before.removal_grace_secs,
                    soulseek_removal_grace_secs: before.soulseek_removal_grace_secs,
                    remove_failed_from_client: before.remove_failed_from_client,
                    orphan_tmp_min_age_secs: before.orphan_tmp_min_age_secs,
                    orphan_sweep_interval_secs: request(7, cadence::ORPHAN_SWEEP_INTERVAL),
                },
                1,
            )
            .await
            .expect("put");
        let after = reconcile(&storage).await.expect("row reads");
        assert_eq!(11, after.reconcile_interval_secs.secs());
        assert_eq!(7, after.orphan_sweep_interval_secs.secs());
        assert_eq!(!before.reconcile_enabled, after.reconcile_enabled);
        storage.close().await;
    }

    #[tokio::test]
    async fn indexer_health_cadence_change_is_observed_on_the_next_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .indexer_health_settings()
            .put(
                &IndexerHealthSettingsUpdate {
                    health_reprobe_secs: request(61, cadence::HEALTH_REPROBE),
                },
                1,
            )
            .await
            .expect("put");
        let after = indexer_health(&storage).await.expect("row reads");
        assert_eq!(61, after.health_reprobe_secs.secs());
        storage.close().await;
    }

    fn request(secs: u64, field: cadence::CadenceField) -> Cadence {
        Cadence::from_request(secs, field).expect("a valid cadence")
    }

    // Each read answers the next period in `script` (`None` a failed read), its last one from then on.
    async fn ticks(script: &[Option<u64>], until: Duration) -> Vec<Tick> {
        let start = Instant::now();
        let mut reads = script.iter().chain(script.last().into_iter().cycle());
        let mut seen = Vec::new();
        let cut = tokio::time::timeout(
            until,
            every(
                move || {
                    let read = reads.next().copied().flatten();
                    async move { read }
                },
                |secs: &u64| Duration::from_secs(*secs),
                0_u32,
                |secs: u64, taken: u32| {
                    seen.push(Tick {
                        at_secs: start.elapsed().as_secs(),
                        period_secs: secs,
                        taken,
                    });
                    async move { taken + 1 }
                },
            ),
        )
        .await;
        assert!(cut.is_err(), "the loop never returns");
        seen
    }

    // The second each tick ran at, every read answering `WOKEN_PERIOD`; `on_tick` sees how many ran before.
    async fn woken_tick_times<F>(wake: &Notify, until: Duration, mut on_tick: F) -> Vec<u64>
    where
        F: FnMut(u32),
    {
        let start = Instant::now();
        let mut seen = Vec::new();
        let cut = tokio::time::timeout(
            until,
            every_or_woken(
                || async { Some(()) },
                |&(): &()| WOKEN_PERIOD,
                wake,
                0_u32,
                |(), taken: u32| {
                    seen.push(start.elapsed().as_secs());
                    on_tick(taken);
                    async move { taken + 1 }
                },
            ),
        )
        .await;
        assert!(cut.is_err(), "the loop never returns");
        seen
    }

    #[tokio::test]
    async fn a_settings_read_that_fails_logs_its_row_and_answers_none() {
        let capture = crate::acquire::shared::test::capture();
        for (table, message) in [
            (
                "webhooks_settings",
                "webhooks-settings read failed; backing off before retry",
            ),
            (
                "reconcile_settings",
                "reconcile-settings read failed; backing off before retry",
            ),
            (
                "indexer_health_settings",
                "indexer-health-settings read failed; backing off before retry",
            ),
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            cider_test_support::fault::drop_table(&storage, table).await;
            let logged_before = capture.text().matches(message).count();

            let answered_none = match table {
                "webhooks_settings" => super::webhooks(&storage).await.is_none(),
                "reconcile_settings" => super::reconcile(&storage).await.is_none(),
                _ => super::indexer_health(&storage).await.is_none(),
            };

            assert_eq!(
                (true, true),
                (
                    answered_none,
                    capture.text().matches(message).count() > logged_before
                ),
                "a failed {table} read answers None and logs `{message}`",
            );
        }
    }
}
