use jiff::Timestamp;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use cider_common::redact::log_excerpt;
use cider_common::settings_validation::INDEXER_URL_LABEL;
use cider_search::{AdapterCache, IndexerProbe, ProbeOutcome, StoredProbe};
use cider_storage::{
    IndexerHealthSettings, IndexerRecord, Prober, SitOutChange, SourceCause, Storage, StorageError,
};

// Keeps the re-probe gentle on trackers rather than firing every enabled probe at once.
const INTER_PROBE_DELAY: Duration = Duration::from_secs(2);

// Logged at tick end under the `ciderd` target so it is visible under the production default filter (`ciderd=info`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ReprobeMetrics {
    considered: usize,
    healthy: usize,
    // Probes that reported reachable-but-failing.
    unhealthy: usize,
    skipped_disabled: usize,
    // Enabled indexers whose stored URL failed the egress guard, never dialled.
    blocked: usize,
    errored: usize,
    // Runs a probe can end, left alone until they are due.
    held: usize,
    // Runs only a search ends, left to the searches, and probes the site rate limited.
    throttled: usize,
    // Probes cider's own limit cut before the indexer answered.
    cut: usize,
    // Rows with no run that a search answered within the cadence, left to their searches.
    busy: usize,
}

/// Run the indexer health re-probe loop forever. Each cycle re-reads its cadence
/// from the `indexer_health_settings` row, so a change applies without a
/// restart.
pub async fn run_health_reprobe_loop(storage: Storage, cache: AdapterCache) {
    let (storage, cache) = (&storage, &cache);
    crate::reload::every(
        || crate::reload::indexer_health(storage),
        |settings: &IndexerHealthSettings| settings.health_reprobe_secs.duration(),
        (),
        move |settings: IndexerHealthSettings, ()| async move {
            reprobe_once(
                storage,
                cache,
                stored_probe(storage, cache),
                Pace {
                    delay: INTER_PROBE_DELAY,
                    cadence: settings.health_reprobe_secs.duration(),
                },
            )
            .await;
        },
    )
    .await;
}

type ProbeResult = Result<StoredProbe, StorageError>;

fn stored_probe(
    storage: &Storage,
    cache: &AdapterCache,
) -> impl Fn(IndexerRecord) -> Pin<Box<dyn Future<Output = ProbeResult> + Send>> + use<> {
    let storage = storage.clone();
    let cache = cache.clone();
    move |record| {
        let storage = storage.clone();
        let cache = cache.clone();
        Box::pin(async move {
            cider_search::probe_stored_indexer(
                &storage,
                &cache,
                &record,
                &cache.policy(),
                Prober::Loop,
            )
            .await
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Pace {
    delay: Duration,
    cadence: Duration,
}

async fn reprobe_once<F, Fut>(
    storage: &Storage,
    cache: &AdapterCache,
    probe: F,
    pace: Pace,
) -> ReprobeMetrics
where
    F: Fn(IndexerRecord) -> Fut,
    Fut: Future<Output = ProbeResult>,
{
    match storage.indexers().list().await {
        Ok(records) => match storage.indexer_search_outcomes().last_answered_at().await {
            Ok(answered) => judge(storage, cache, probe, pace, records, &answered).await,
            Err(err) => {
                tracing::warn!(error = %err, "indexer health re-probe could not read when searches last answered; retrying next tick");
                ReprobeMetrics::default()
            }
        },
        Err(err) => {
            tracing::warn!(error = %err, "indexer health re-probe could not list indexers; retrying next tick");
            ReprobeMetrics::default()
        }
    }
}

async fn judge<F, Fut>(
    storage: &Storage,
    cache: &AdapterCache,
    probe: F,
    pace: Pace,
    records: Vec<IndexerRecord>,
    answered: &HashMap<i64, i64>,
) -> ReprobeMetrics
where
    F: Fn(IndexerRecord) -> Fut,
    Fut: Future<Output = ProbeResult>,
{
    let policy = cache.policy();
    let mut metrics = ReprobeMetrics::default();
    for record in records {
        if !record.enabled {
            metrics.skipped_disabled += 1;
            continue;
        }
        // A row written before the API write boundary guarded the URL never
        // passed that check, so the loop re-validates before dialling.
        if let Some(reason) = policy.block_reason(&record.url, INDEXER_URL_LABEL) {
            metrics.blocked += 1;
            match cider_search::note_blocked_indexer(storage, cache, &record, &reason).await {
                Ok(change) => log_change(&record, change, &reason),
                Err(err) => {
                    tracing::warn!(indexer_id = record.id, error = %err, "indexer health re-probe could not record a blocked indexer");
                    metrics.errored += 1;
                }
            }
            continue;
        }
        let Some(record) = allowed(storage, record, &mut metrics).await else {
            continue;
        };
        let now = Timestamp::now().as_second();
        let answered_at = answered.get(&record.id).copied();
        match &record.sit_out {
            Some(run) if run.cause().is_search_cleared() => {
                metrics.throttled += 1;
                continue;
            }
            Some(run) if !run.due(now) => {
                metrics.held += 1;
                continue;
            }
            None if busy(&record, answered_at, now, pace.cadence) => {
                metrics.busy += 1;
                continue;
            }
            Some(_) | None => {}
        }
        // Gentle gap between probes; skip it before the first probe so a tick
        // with a single indexer pays no idle delay.
        if metrics.considered > 0 && !pace.delay.is_zero() {
            tokio::time::sleep(pace.delay).await;
        }
        metrics.considered += 1;
        match probe(record.clone()).await {
            Ok(stored) => {
                metrics.count(&stored.probe);
                log_change(&record, stored.change, probe_reason(&stored.probe));
            }
            Err(err) => {
                tracing::warn!(indexer_id = record.id, error = %err, "indexer health re-probe could not record a probe");
                metrics.errored += 1;
            }
        }
    }

    log_tick(&metrics);
    metrics
}

// A row checked once whose searches answered within the cadence needs no probe: they already show it answers.
fn busy(record: &IndexerRecord, answered_at: Option<i64>, now: i64, cadence: Duration) -> bool {
    record.last_health_check_at.is_some()
        && answered_at.is_some_and(|at| now.abs_diff(at) < cadence.as_secs())
}

async fn allowed(
    storage: &Storage,
    record: IndexerRecord,
    metrics: &mut ReprobeMetrics,
) -> Option<IndexerRecord> {
    if !matches!(&record.sit_out, Some(run) if run.cause() == SourceCause::Blocked) {
        return Some(record);
    }
    match storage.sit_outs().end_blocked(record.id).await {
        Ok(SitOutChange::Ended) => {
            log_change(&record, SitOutChange::Ended, "");
            Some(IndexerRecord {
                sit_out: None,
                ..record
            })
        }
        Ok(_) => Some(record),
        Err(err) => {
            tracing::warn!(indexer_id = record.id, error = %err, "indexer health re-probe could not read whether an indexer is still blocked");
            metrics.errored += 1;
            None
        }
    }
}

impl ReprobeMetrics {
    const fn count(&mut self, probe: &IndexerProbe) {
        match probe {
            IndexerProbe::Verdict(ProbeOutcome::Healthy) => self.healthy += 1,
            IndexerProbe::Verdict(
                ProbeOutcome::Unhealthy(_) | ProbeOutcome::LocalNetworkRefused(_),
            ) => self.unhealthy += 1,
            IndexerProbe::RateLimited { .. } => self.throttled += 1,
            IndexerProbe::Cut { .. } => self.cut += 1,
        }
    }
}

fn probe_reason(probe: &IndexerProbe) -> &str {
    match probe {
        IndexerProbe::Verdict(outcome) => outcome.reason().unwrap_or_default(),
        IndexerProbe::RateLimited { reason, .. } | IndexerProbe::Cut { reason } => reason,
    }
}

// One line per tick, not per row: a misconfigured indexer would otherwise
// warn on every pass forever.
fn log_tick(metrics: &ReprobeMetrics) {
    if 0 < metrics.blocked {
        tracing::warn!(
            blocked = metrics.blocked,
            "indexer health re-probe refused to dial indexers whose stored url is not a permitted \
             egress target; fix the url or turn on Allow local-network addresses in \
             Settings → Network",
        );
    }

    tracing::info!(
        considered = metrics.considered,
        healthy = metrics.healthy,
        unhealthy = metrics.unhealthy,
        skipped_disabled = metrics.skipped_disabled,
        blocked = metrics.blocked,
        errored = metrics.errored,
        held = metrics.held,
        throttled = metrics.throttled,
        cut = metrics.cut,
        busy = metrics.busy,
        "indexer health re-probe tick complete",
    );
}

// A run that began or changed its cause is logged with its reason, an ended one as a recovery; a run counting one more of the same failure is not, since a reason can carry per-request tokens (an upstream page's ray id).
fn log_change(record: &IndexerRecord, change: SitOutChange, reason: &str) {
    match change {
        SitOutChange::Began(cause) => log_changed_cause(record, cause, reason),
        SitOutChange::Grew { from, to } if from != to => log_changed_cause(record, to, reason),
        SitOutChange::Ended => tracing::info!(
            indexer_id = record.id,
            indexer = %record.name,
            "indexer recovered",
        ),
        SitOutChange::Grew { .. } | SitOutChange::Unchanged => {}
    }
}

fn log_changed_cause(record: &IndexerRecord, cause: SourceCause, reason: &str) {
    tracing::warn!(
        indexer_id = record.id,
        indexer = %record.name,
        cause = cause.as_str(),
        reason = %log_excerpt(reason),
        "indexer health changed",
    );
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::future::{Ready, ready};
    use std::sync::Arc;
    use std::time::Duration;

    use cider_common::log_capture::LogCapture;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{ApiKeyCredential, FormLoginCredential, IndexerAuth, TrackerKind};
    use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
    use cider_search::{AdapterCache, IndexerProbe, ProbeOutcome, StoredProbe};
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{
        IndexerRecord, IndexerSearchOutcome, IndexerUpdate, Judge, NewIndexer, ProbeReport,
        ProbeVerdict, Prober, SearchDial, SearchOutcomeKind, SitOut, SitOutChange, SourceCause,
        Storage,
    };
    use jiff::Timestamp;
    use serde_json::{Value, json};
    use tokio::task::JoinHandle;
    use url::Url;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Pace, ProbeResult, ReprobeMetrics, reprobe_once, stored_probe};

    const CADENCE: i64 = 900;
    const PACE: Pace = Pace {
        delay: Duration::ZERO,
        cadence: Duration::from_secs(CADENCE.unsigned_abs()),
    };
    const FORM_LOGIN_HOLD: i64 = 6 * 60 * 60;

    fn new_indexer(name: &str, enabled: bool) -> NewIndexer {
        new_indexer_at(name, enabled, "https://tracker.example/api")
    }

    fn new_indexer_at(name: &str, enabled: bool, url: &str) -> NewIndexer {
        NewIndexer {
            auth: IndexerAuth::None,
            enabled,
            ..test_util::new_indexer(name, TrackerKind::Newznab, url, &[2040])
        }
    }

    fn form_login_indexer(name: &str) -> NewIndexer {
        NewIndexer {
            kind: TrackerKind::Rutracker,
            url: "https://rutracker.example/".to_owned(),
            auth: IndexerAuth::FormLogin(FormLoginCredential::new(
                "alice".to_owned(),
                "hunter2".to_owned(),
            )),
            ..new_indexer(name, true)
        }
    }

    async fn create(storage: &Storage, indexer: &NewIndexer) -> i64 {
        storage.indexers().create(indexer).await.expect("create").id
    }

    fn canned(
        outcome: fn(&IndexerRecord) -> (ProbeOutcome, SitOutChange),
    ) -> impl Fn(IndexerRecord) -> Ready<ProbeResult> {
        move |record| {
            let (probe, change) = outcome(&record);
            ready(Ok(StoredProbe {
                probe: IndexerProbe::Verdict(probe),
                change,
            }))
        }
    }

    fn never_dialled(_record: &IndexerRecord) -> (ProbeOutcome, SitOutChange) {
        panic!("this indexer must not be probed this tick")
    }

    fn healthy(_record: &IndexerRecord) -> (ProbeOutcome, SitOutChange) {
        (ProbeOutcome::Healthy, SitOutChange::Unchanged)
    }

    fn quiet() -> AdapterCache {
        AdapterCache::with_policy(EgressPolicy::new(false))
    }

    async fn tick(
        storage: &Storage,
        outcome: fn(&IndexerRecord) -> (ProbeOutcome, SitOutChange),
    ) -> ReprobeMetrics {
        reprobe_once(storage, &quiet(), canned(outcome), PACE).await
    }

    async fn stored_tick_with(storage: &Storage, cache: &AdapterCache) -> ReprobeMetrics {
        reprobe_once(storage, cache, stored_probe(storage, cache), PACE).await
    }

    async fn stored_tick(storage: &Storage) -> ReprobeMetrics {
        stored_tick_with(storage, &AdapterCache::with_policy(EgressPolicy::new(true))).await
    }

    async fn run_of(storage: &Storage, id: i64) -> Option<SitOut> {
        storage
            .indexers()
            .by_id(id)
            .await
            .expect("by_id")
            .expect("the row exists")
            .sit_out
    }

    async fn checked_at(storage: &Storage, id: i64) -> Option<i64> {
        storage
            .indexers()
            .by_id(id)
            .await
            .expect("by_id")
            .expect("the row exists")
            .last_health_check_at
    }

    async fn searched(storage: &Storage, id: i64, at: i64, kind: SearchOutcomeKind) {
        storage
            .sit_outs()
            .note_search(
                at,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: id,
                        kind,
                        cache: None,
                        duration: Duration::from_secs(1),
                    },
                    reason: format!("indexer said {}", kind.as_str()),
                    retry_after: None,
                }],
            )
            .await
            .expect("a search is noted");
    }

    async fn probed(storage: &Storage, id: i64, at: i64, cause: SourceCause) {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: at,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: ProbeVerdict::Failed {
                    cause,
                    reason: format!("probe said {}", cause.as_str()),
                },
            })
            .await
            .expect("a probe is noted");
    }

    async fn passed(storage: &Storage, id: i64, at: i64) {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: at,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_secs(1),
                verdict: ProbeVerdict::Passed { cache: None },
            })
            .await
            .expect("a probe is noted");
    }

    #[tokio::test]
    async fn probes_each_enabled_indexer_with_no_run_and_counts_its_verdict() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create(&storage, &new_indexer("healthy", true)).await;
        create(&storage, &new_indexer("dead", true)).await;

        let metrics = tick(&storage, |record| {
            if record.name == "dead" {
                (
                    ProbeOutcome::Unhealthy("connection refused".to_owned()),
                    SitOutChange::Began(SourceCause::Unreachable),
                )
            } else {
                (ProbeOutcome::Healthy, SitOutChange::Unchanged)
            }
        })
        .await;

        assert_eq!(
            (2, 1, 1, 0),
            (
                metrics.considered,
                metrics.healthy,
                metrics.unhealthy,
                metrics.errored
            )
        );
    }

    #[tokio::test]
    async fn the_loop_never_probes_a_run_only_a_search_ends_lapsed_or_not() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let limited = create(&storage, &new_indexer("limited", true)).await;
        let lapsed = create(&storage, &new_indexer("lapsed", true)).await;
        let slow = create(&storage, &new_indexer("slow", true)).await;
        searched(&storage, limited, now, SearchOutcomeKind::RateLimited).await;
        searched(
            &storage,
            lapsed,
            now - 3_600,
            SearchOutcomeKind::RateLimited,
        )
        .await;
        for at in [now - 30, now - 20, now - 10] {
            searched(&storage, slow, at, SearchOutcomeKind::TimedOut).await;
        }

        let metrics = tick(&storage, never_dialled).await;

        assert_eq!(
            (0, 3),
            (metrics.considered, metrics.throttled),
            "a rate limit, a lapsed one and a run of timeouts are left to the searches",
        );
    }

    #[tokio::test]
    async fn a_rate_limited_probe_counts_as_throttled() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create(&storage, &new_indexer("limited", true)).await;

        let metrics = reprobe_once(
            &storage,
            &quiet(),
            |_| {
                ready(Ok(StoredProbe {
                    probe: IndexerProbe::RateLimited {
                        reason: "indexer rate limited".to_owned(),
                        retry_after: None,
                    },
                    change: SitOutChange::Began(SourceCause::RateLimited),
                }))
            },
            PACE,
        )
        .await;

        assert_eq!(
            (1, 1, 0),
            (metrics.considered, metrics.throttled, metrics.unhealthy)
        );
    }

    #[tokio::test]
    async fn a_cut_test_search_counts_as_a_cut_not_unhealthy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        create(&storage, &new_indexer("slskd", true)).await;

        let metrics = reprobe_once(
            &storage,
            &quiet(),
            |_| {
                ready(Ok(StoredProbe {
                    probe: IndexerProbe::Cut {
                        reason: "timed out: the search waited for its turn".to_owned(),
                    },
                    change: SitOutChange::Unchanged,
                }))
            },
            PACE,
        )
        .await;

        assert_eq!(
            (1, 1, 0),
            (metrics.considered, metrics.cut, metrics.unhealthy),
            "a cut test search counts as a cut on the tick line, never as unhealthy",
        );
    }

    #[tokio::test]
    async fn skips_disabled_indexers_without_probing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let disabled = create(&storage, &new_indexer("disabled", false)).await;

        let metrics = tick(&storage, never_dialled).await;

        assert_eq!((0, 1), (metrics.considered, metrics.skipped_disabled));
        assert_eq!(None, checked_at(&storage, disabled).await);
    }

    #[tokio::test]
    async fn blocks_a_private_url_without_probing_and_records_the_egress_reason() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let blocked = create(
            &storage,
            &new_indexer_at("internal", true, "http://169.254.169.254/api"),
        )
        .await;

        let metrics = tick(&storage, never_dialled).await;
        let run = run_of(&storage, blocked).await.expect("a blocked run");

        assert_eq!(
            (
                (0, 1),
                SourceCause::Blocked,
                "indexer url host must not be a link-local or cloud-metadata address",
                true
            ),
            (
                (metrics.considered, metrics.blocked),
                run.cause(),
                run.detail().as_str(),
                checked_at(&storage, blocked).await.is_some(),
            ),
            "the stored reason mirrors the API write-boundary guard's message",
        );
    }

    #[tokio::test]
    async fn a_still_blocked_row_is_not_rewritten_on_the_next_tick() {
        const SENTINEL: i64 = 4_242;

        let TestStorage { storage, dir: _dir } = storage().await;
        let blocked = create(
            &storage,
            &new_indexer_at("internal", true, "http://169.254.169.254/api"),
        )
        .await;
        storage
            .sit_outs()
            .note_blocked(
                blocked,
                SENTINEL,
                "indexer url host must not be a link-local or cloud-metadata address",
            )
            .await
            .expect("an earlier tick's verdict");
        let first = run_of(&storage, blocked).await;

        let second = tick(&storage, never_dialled).await;

        assert_eq!(
            (1, Some(SENTINEL), first),
            (
                second.blocked,
                checked_at(&storage, blocked).await,
                run_of(&storage, blocked).await
            ),
            "an unchanged block is counted but not written again",
        );
    }

    #[tokio::test]
    async fn a_blocked_run_ends_on_the_first_tick_the_policy_allows_the_url() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let lan = create(
            &storage,
            &new_indexer_at("lan", true, "http://10.0.0.5:9117/api"),
        )
        .await;
        let policy = EgressPolicy::new(false);

        let before = reprobe_once(
            &storage,
            &AdapterCache::with_policy(policy.clone()),
            canned(never_dialled),
            PACE,
        )
        .await;
        let blocked = run_of(&storage, lan).await.map(|run| run.cause());
        policy.set_allow_private(true);
        let after = reprobe_once(
            &storage,
            &AdapterCache::with_policy(policy.clone()),
            canned(healthy),
            PACE,
        )
        .await;

        assert_eq!(
            ((1, 0), Some(SourceCause::Blocked), (0, 1, 1), None),
            (
                (before.blocked, before.considered),
                blocked,
                (after.blocked, after.considered, after.healthy),
                run_of(&storage, lan).await,
            ),
            "the tick the opt-in reaches ends the blocked run and probes the row at once",
        );
    }

    #[tokio::test]
    async fn a_due_run_a_probe_started_is_probed_and_one_not_due_is_held() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let due = create(&storage, &new_indexer("due", true)).await;
        let waiting = create(&storage, &new_indexer("waiting", true)).await;
        probed(&storage, due, now - CADENCE, SourceCause::AuthRefused).await;
        probed(&storage, waiting, now, SourceCause::AuthRefused).await;

        let metrics = tick(&storage, |record| {
            assert_eq!("due", record.name, "only the due run is probed");
            (ProbeOutcome::Healthy, SitOutChange::Ended)
        })
        .await;

        assert_eq!((1, 1), (metrics.considered, metrics.held));
    }

    #[tokio::test]
    async fn a_row_a_search_answered_within_the_cadence_is_busy_and_one_answered_before_is_probed()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let busy = create(&storage, &new_indexer("busy", true)).await;
        let quiet = create(&storage, &new_indexer("quiet", true)).await;
        for id in [busy, quiet] {
            passed(&storage, id, now - 2 * CADENCE).await;
        }
        searched(&storage, busy, now - 60, SearchOutcomeKind::Answered).await;
        searched(&storage, quiet, now - CADENCE, SearchOutcomeKind::Answered).await;

        let metrics = tick(&storage, |record| {
            assert_eq!("quiet", record.name, "only the row not answered lately");
            (ProbeOutcome::Healthy, SitOutChange::Unchanged)
        })
        .await;

        assert_eq!(
            (
                ReprobeMetrics {
                    considered: 1,
                    healthy: 1,
                    busy: 1,
                    ..ReprobeMetrics::default()
                },
                Some(now - 2 * CADENCE)
            ),
            (metrics, checked_at(&storage, busy).await),
            "a row its searches answered within the cadence is left to them, unchecked; one \
             answered a cadence ago or more is probed",
        );
    }

    #[tokio::test]
    async fn a_passing_probe_is_no_answer_that_leaves_a_row_busy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let probed_only = create(&storage, &new_indexer("probed", true)).await;
        passed(&storage, probed_only, now - 60).await;

        let metrics = tick(&storage, healthy).await;

        assert_eq!(
            ReprobeMetrics {
                considered: 1,
                healthy: 1,
                ..ReprobeMetrics::default()
            },
            metrics,
            "the loop's own passing probe is no search answer",
        );
    }

    #[tokio::test]
    async fn a_row_never_checked_is_probed_whatever_its_searches_answered() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let fresh = create(&storage, &new_indexer("fresh", true)).await;
        searched(&storage, fresh, now - 60, SearchOutcomeKind::Answered).await;

        let metrics = tick(&storage, healthy).await;

        assert_eq!(
            ReprobeMetrics {
                considered: 1,
                healthy: 1,
                ..ReprobeMetrics::default()
            },
            metrics,
            "a row with no health check yet gets its first one",
        );
    }

    #[tokio::test]
    async fn a_due_run_is_judged_though_a_search_answered_within_the_cadence() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let failing = create(&storage, &new_indexer("failing", true)).await;
        searched(&storage, failing, now - 120, SearchOutcomeKind::Answered).await;
        probed(&storage, failing, now - 60, SourceCause::Unreachable).await;
        age_run(&storage, failing).await;

        let metrics = tick(&storage, |_record| {
            (ProbeOutcome::Healthy, SitOutChange::Ended)
        })
        .await;

        assert_eq!(
            ReprobeMetrics {
                considered: 1,
                healthy: 1,
                ..ReprobeMetrics::default()
            },
            metrics,
            "a run its probe judges is judged once due, whatever the searches answered",
        );
    }

    #[tokio::test]
    async fn a_refused_form_login_waits_six_hours_and_a_cookie_login_the_cadence() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let form = create(&storage, &form_login_indexer("rutracker")).await;
        let cookie = create(
            &storage,
            &NewIndexer {
                auth: IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())),
                ..new_indexer("api-key", true)
            },
        )
        .await;
        probed(&storage, form, now - CADENCE, SourceCause::AuthRefused).await;
        probed(&storage, cookie, now - CADENCE, SourceCause::AuthRefused).await;

        let metrics = tick(&storage, |record| {
            assert_eq!("api-key", record.name, "the form login is held");
            (
                ProbeOutcome::Unhealthy("indexer auth failed: bad key".to_owned()),
                SitOutChange::Grew {
                    from: SourceCause::AuthRefused,
                    to: SourceCause::AuthRefused,
                },
            )
        })
        .await;

        assert_eq!(
            (1, 1),
            (metrics.considered, metrics.held),
            "a refused api-key login is judged the tick after its cadence; a refused form \
             login only after six hours, restart or not",
        );
    }

    #[tokio::test]
    async fn a_refused_form_login_is_probed_once_its_six_hours_have_passed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let form = create(&storage, &form_login_indexer("rutracker")).await;
        probed(
            &storage,
            form,
            now - FORM_LOGIN_HOLD,
            SourceCause::Challenged,
        )
        .await;

        let metrics = tick(&storage, |_record| {
            (
                ProbeOutcome::Unhealthy(
                    "indexer behind a bot challenge (403 Forbidden)".to_owned(),
                ),
                SitOutChange::Grew {
                    from: SourceCause::Challenged,
                    to: SourceCause::Challenged,
                },
            )
        })
        .await;

        assert_eq!((1, 0), (metrics.considered, metrics.held));
    }

    #[tokio::test]
    async fn an_address_edit_makes_a_held_run_due_and_a_re_enable_does_not() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = Timestamp::now().as_second();
        let edited = create(&storage, &form_login_indexer("edited")).await;
        let toggled = create(&storage, &form_login_indexer("toggled")).await;
        for id in [edited, toggled] {
            probed(&storage, id, now, SourceCause::AuthRefused).await;
        }
        storage
            .indexers()
            .update(
                edited,
                &IndexerUpdate {
                    url: Some("https://moved.example/".to_owned()),
                    ..IndexerUpdate::default()
                },
                now,
            )
            .await
            .expect("an address edit");
        let set_enabled = |enabled| IndexerUpdate {
            enabled: Some(enabled),
            ..IndexerUpdate::default()
        };
        for enabled in [false, true] {
            storage
                .indexers()
                .update(toggled, &set_enabled(enabled), now)
                .await
                .expect("toggle");
        }

        let metrics = tick(&storage, |record| {
            assert_eq!("edited", record.name, "only the edited row is due");
            (ProbeOutcome::Healthy, SitOutChange::Ended)
        })
        .await;

        assert_eq!((1, 1), (metrics.considered, metrics.held));
    }

    fn lines_naming(capture: &LogCapture, marker: &str) -> usize {
        capture
            .text()
            .lines()
            .filter(|line| line.contains(marker))
            .count()
    }

    #[tokio::test]
    async fn a_run_s_start_is_logged_once_with_its_reason_and_its_end_as_a_recovery() {
        const FAILING: &str = "MARK_indexer_health_change_failing";
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _dir } = storage().await;
        create(&storage, &new_indexer(FAILING, true)).await;

        for change in [
            SitOutChange::Began(SourceCause::Unreachable),
            SitOutChange::Grew {
                from: SourceCause::Unreachable,
                to: SourceCause::Unreachable,
            },
        ] {
            reprobe_once(
                &storage,
                &quiet(),
                move |_record| {
                    ready(Ok(StoredProbe {
                        probe: IndexerProbe::Verdict(ProbeOutcome::Unhealthy(
                            "connection refused: Ray ID 1".to_owned(),
                        )),
                        change,
                    }))
                },
                PACE,
            )
            .await;
        }
        let failing_lines = lines_naming(capture, FAILING);
        tick(&storage, |_record| {
            (ProbeOutcome::Healthy, SitOutChange::Ended)
        })
        .await;

        assert!(
            capture.has_line_with(&["WARN", FAILING, "connection refused", "unreachable"]),
            "the start is logged with its cause and reason: {}",
            capture.text(),
        );
        assert!(
            capture.has_line_with(&["INFO", FAILING, "indexer recovered"]),
            "the end is logged: {}",
            capture.text(),
        );
        assert_eq!(
            1, failing_lines,
            "a run counting one more of the same failure is not logged again, after a restart \
             included"
        );
    }

    async fn failure_hook() -> (MockServer, AdapterCache, JoinHandle<()>) {
        let hook = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&hook)
            .await;
        let subscriber = Subscriber::new(
            "ops",
            SafeWebhookUrl::from_url_trusted(
                Url::parse(&format!("{}/hook", hook.uri())).expect("subscriber url"),
            ),
            None,
            vec!["cider.indexer.*".to_owned()],
        );
        let (events, dispatcher) =
            EventBus::start(BusConfig::default(), vec![subscriber]).expect("event bus");
        (
            hook,
            AdapterCache::new(EgressPolicy::new(true), Arc::new(events)),
            dispatcher,
        )
    }

    // Every event `hook` received, once every handle of its bus is dropped.
    async fn published(
        hook: &MockServer,
        dispatcher: JoinHandle<()>,
    ) -> Vec<(Value, Value, Value)> {
        dispatcher
            .await
            .expect("the dispatcher drains its deliveries");
        hook.received_requests()
            .await
            .expect("requests recorded")
            .iter()
            .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
            .map(|event| {
                (
                    event["type"].clone(),
                    event["subject"].clone(),
                    event["data"].clone(),
                )
            })
            .collect()
    }

    // A new key makes the run due at once.
    async fn age_run(storage: &Storage, id: i64) {
        let now = Timestamp::now();
        storage
            .indexers()
            .update(
                id,
                &IndexerUpdate {
                    auth: Some(IndexerAuth::ApiKey(ApiKeyCredential::new(format!(
                        "key-{}",
                        now.as_nanosecond()
                    )))),
                    ..IndexerUpdate::default()
                },
                now.as_second(),
            )
            .await
            .expect("the run is due");
    }

    #[tokio::test]
    async fn each_run_a_probe_begins_is_published_once() {
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = create(
            &storage,
            &new_indexer_at("dead", true, &format!("{}/api", server.uri())),
        )
        .await;
        let (hook, cache, dispatcher) = failure_hook().await;
        for caps in [500, 500, 200, 500] {
            let template = if caps == 200 {
                ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>")
            } else {
                ResponseTemplate::new(caps)
            };
            let answering = Mock::given(method("GET"))
                .and(query_param("t", "caps"))
                .respond_with(template)
                .mount_as_scoped(&server)
                .await;
            stored_tick_with(&storage, &cache).await;
            drop(answering);
            age_run(&storage, id).await;
        }
        drop(cache);

        let failed = (
            json!("cider.indexer.failed.v1"),
            json!("indexer/dead"),
            json!({
                "indexer": "dead",
                "reason": "indexer unreachable: upstream 500 Internal Server Error: "
            }),
        );
        assert_eq!(
            vec![failed.clone(), failed],
            published(&hook, dispatcher).await,
            "the first failure and the one after the recovery are published, the repeat is not",
        );
    }

    #[tokio::test]
    async fn a_form_login_a_bot_challenge_refuses_waits_out_six_hours() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/forum/login.php"))
            .respond_with(
                ResponseTemplate::new(403)
                    .append_header("cf-mitigated", "challenge")
                    .set_body_string("<title>Just a moment...</title>"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = create(
            &storage,
            &NewIndexer {
                url: format!("{}/", server.uri()),
                ..form_login_indexer("rutracker")
            },
        )
        .await;

        let first = stored_tick(&storage).await;
        let second = stored_tick(&storage).await;
        let run = run_of(&storage, id).await.expect("a run");

        assert_eq!(
            (
                ((1, 0), (0, 1)),
                (
                    SourceCause::Challenged,
                    Judge::Probe,
                    FORM_LOGIN_HOLD,
                    "indexer behind a bot challenge (403 Forbidden)"
                )
            ),
            (
                (
                    (first.considered, first.held),
                    (second.considered, second.held)
                ),
                (
                    run.cause(),
                    run.judge(),
                    run.until() - run.since(),
                    run.detail().as_str()
                )
            ),
            "a challenged form login is parked for 6 h, judged by its health probe",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_passing_health_probe_ends_a_challenged_run_a_probe_started() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = create(
            &storage,
            &new_indexer_at("challenged", true, &format!("{}/api", server.uri())),
        )
        .await;
        probed(
            &storage,
            id,
            Timestamp::now().as_second() - CADENCE,
            SourceCause::Challenged,
        )
        .await;

        let metrics = stored_tick(&storage).await;

        assert_eq!(
            ((1, 1), None),
            (
                (metrics.considered, metrics.healthy),
                run_of(&storage, id).await
            ),
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_due_run_searches_started_is_judged_by_a_test_search_not_its_health_probe() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
            )
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = create(
            &storage,
            &new_indexer_at("failing", true, &format!("{}/api", server.uri())),
        )
        .await;
        let now = Timestamp::now().as_second();
        for at in [now - CADENCE - 20, now - CADENCE - 10, now - CADENCE] {
            searched(&storage, id, at, SearchOutcomeKind::Unreachable).await;
        }

        let metrics = stored_tick(&storage).await;

        assert_eq!(
            ((1, 1), None),
            (
                (metrics.considered, metrics.healthy),
                run_of(&storage, id).await
            ),
            "the run searches started is readmitted by a test search",
        );
        server.verify().await;
    }

    fn slskd_application(state: &str, logged_in: bool) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "server": {"state": state, "isConnected": logged_in, "isLoggedIn": logged_in}
        }))
    }

    #[tokio::test]
    async fn an_slskd_off_the_soulseek_network_is_judged_on_the_cadence_until_it_logs_in() {
        let server = MockServer::start().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = create(
            &storage,
            &NewIndexer {
                kind: TrackerKind::Soulseek,
                auth: IndexerAuth::ApiKey(ApiKeyCredential::new("slskd-key".to_owned())),
                categories: cider_storage::test_util::categories(&[3000]),
                ..new_indexer_at("slskd", true, &server.uri())
            },
        )
        .await;
        let off_network = Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(slskd_application("Disconnecting", false))
            .expect(2)
            .mount_as_scoped(&server)
            .await;

        let first = stored_tick(&storage).await;
        let held = stored_tick(&storage).await;
        age_run(&storage, id).await;
        let due = stored_tick(&storage).await;
        let run = run_of(&storage, id).await.expect("a run");
        drop(off_network);
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(slskd_application("Connected, LoggedIn", true))
            .mount(&server)
            .await;
        age_run(&storage, id).await;
        stored_tick(&storage).await;

        assert_eq!(
            (
                [(1, 0), (0, 1), (1, 0)],
                (
                    SourceCause::Failed,
                    "indexer error: slskd is not logged in to the Soulseek network (its server \
                     state is Disconnecting)"
                ),
                None
            ),
            (
                [first, held, due].map(|tick| (tick.considered, tick.held)),
                (run.cause(), run.detail().as_str()),
                run_of(&storage, id).await,
            ),
            "an slskd off the Soulseek network is no refused login: it is judged on the \
             cadence and readmitted on the first probe after slskd logs back in",
        );
    }
}
