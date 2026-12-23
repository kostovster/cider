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
mod test;
