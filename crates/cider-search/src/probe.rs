//! Live health probes for configured indexers and download clients.
//!
//! Building the client needs the adapter factories,
//! which live in adapter crates (`cider-indexers`, `cider-download`) — and
//! `cider-api` may not depend on adapter crates. So the
//! probe lives here, in an orchestrator that already composes those
//! adapters via their traits.

use std::error::Error as StdError;
use std::fmt::Display;
use std::time::{Duration, Instant};

use cider_common::redact::redact_url_for_display;
use cider_common::settings_validation::{EgressPolicy, INDEXER_URL_LABEL};
use cider_core::{IndexerTimeout, TrackerKind};
use cider_download::{CategoryWrites, DownloadClient, DownloadError, build as build_download};
use cider_http::cache::CacheStatus;
use cider_http::egress;
use cider_indexers::{Indexer, IndexerError, SearchRequest, build as build_tracker};
use cider_storage::{
    ClientVerdict, DownloadClientRecord, IndexerRecord, Judge, ProbeReport, ProbeVerdict, Prober,
    SitOutChange, SourceCause, Storage, StorageError,
};
use jiff::Timestamp;

use crate::AdapterCache;
use crate::adapters;
use crate::orchestrator::{FailureKind, SearchContext, fanout_deadline};
use crate::service;

/// An indexer probe's health verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Healthy,
    /// The indexer failed (unreachable, auth, …). Carries the reason for the operator.
    Unhealthy(String),
    /// Its address is on this machine or the home network, and only the
    /// operator's local-network switch keeps cider from it. Carries the
    /// guard's wording.
    LocalNetworkRefused(String),
}

/// What probing an indexer found: a health verdict, or its site's rate limit,
/// which is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexerProbe {
    /// The probe's verdict on the indexer's health.
    Verdict(ProbeOutcome),
    /// The site answered with a rate limit, naming a wait or not.
    RateLimited {
        /// The adapter's words for it.
        reason: String,
        /// The wait the site named.
        retry_after: Option<Duration>,
    },
    /// cider's own limit cut the probe before the indexer answered, so it
    /// judged nothing.
    Cut {
        /// The adapter's words for it.
        reason: String,
    },
}

/// What probing a stored indexer found, and how it moved the indexer's run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProbe {
    pub probe: IndexerProbe,
    pub change: SitOutChange,
}

impl ProbeOutcome {
    /// Why it failed, or `None` when it passed.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Healthy => None,
            Self::Unhealthy(reason) | Self::LocalNetworkRefused(reason) => Some(reason),
        }
    }

    fn refused_by(policy: &EgressPolicy, url: &str) -> Option<Self> {
        policy
            .block_reason(url, INDEXER_URL_LABEL)
            .map(|reason| Self::failed(&reason, policy.refuses_as_local(url)))
    }

    fn failed<T>(reason: &T, refused_locally: bool) -> Self
    where
        T: Display + ?Sized,
    {
        let reason = redacted_reason(reason);
        if refused_locally {
            Self::LocalNetworkRefused(reason)
        } else {
            Self::Unhealthy(reason)
        }
    }
}

// What a test search asks for, and how many results: any answer before its
// deadline passes, with releases or none.
const TEST_SEARCH_QUERY: &str = "test";
const TEST_SEARCH_LIMIT: u32 = 1;

const AS_A_SOURCE: &str = "As a source: ";
const AS_A_CLIENT: &str = "As a download client: ";

/// Probe `record` as `by` probes it, by the probe its run's judge names, and
/// record the probe on its run.
///
/// A URL `policy` refuses is never dialled and records nothing. A failure the
/// probe announces is published on `cache`'s bus.
///
/// # Errors
/// The [`StorageError`] of a failed write.
pub async fn probe_stored_indexer(
    storage: &Storage,
    cache: &AdapterCache,
    record: &IndexerRecord,
    policy: &EgressPolicy,
    by: Prober,
) -> Result<StoredProbe, StorageError> {
    if let Some(refused) = ProbeOutcome::refused_by(policy, &record.url) {
        return Ok(StoredProbe {
            probe: IndexerProbe::Verdict(refused),
            change: SitOutChange::Unchanged,
        });
    }
    let judge = judge_of(record, by);
    let context = match by {
        Prober::Loop => SearchContext::Background,
        Prober::Operator => SearchContext::ApiRequest,
    };
    let probed_at = Timestamp::now().as_second();
    let started = Instant::now();
    let Probed { probe, verdict } = probe_as(record, policy, judge, context).await;
    let report = ProbeReport {
        indexer_id: record.id,
        probed_at,
        by,
        judge,
        duration: started.elapsed(),
        verdict,
    };
    record_probe(storage, cache, &record.name, &report)
        .await
        .map(|change| StoredProbe { probe, change })
}

async fn record_probe(
    storage: &Storage,
    cache: &AdapterCache,
    name: &str,
    report: &ProbeReport,
) -> Result<SitOutChange, StorageError> {
    let reason = match &report.verdict {
        ProbeVerdict::Passed { .. } | ProbeVerdict::Cut => "",
        ProbeVerdict::RateLimited { reason, .. } | ProbeVerdict::Failed { reason, .. } => reason,
    };
    storage
        .sit_outs()
        .note_probe(report)
        .await
        .inspect(|change| crate::health::announce(cache, name, *change, reason))
}

// A Soulseek search settles over 30-60 s, past an API request's ceiling, so a Test checks slskd's login where it would search.
fn judge_of(record: &IndexerRecord, by: Prober) -> Judge {
    let judge = match (&record.sit_out, by) {
        (None, _) => Judge::Probe,
        (Some(run), Prober::Operator) if run.cause().is_search_cleared() => Judge::Search,
        (Some(run), Prober::Loop | Prober::Operator) => run.judge(),
    };
    if matches!(record.kind, TrackerKind::Soulseek) && by == Prober::Operator {
        Judge::Probe
    } else {
        judge
    }
}

// A probe error routinely embeds the indexer/download URL — reqwest's transport-error `Display` formats the full URL, which for a private tracker carries the apikey in its query string.
pub fn redacted_reason<T>(reason: &T) -> String
where
    T: Display + ?Sized,
{
    redact_url_for_display(&reason.to_string())
}

// Whether the guard refused the record's own host, once its name resolved, for
// an address the operator's switch admits.
fn refused_locally(err: &(dyn StdError + 'static), url: &str) -> bool {
    egress::refusal(err).is_some_and(|refused| refused.is_local_host_of(url))
}

// Under `ApiRequest` a budget from `fanout_deadline` stays under 30s, so the on-demand `POST /test` probe never rides cider-api's 30s router layer.
async fn within_budget<F>(budget: Duration, probe: F) -> Result<F::Output, String>
where
    F: Future,
{
    tokio::time::timeout(budget, probe)
        .await
        .map_err(|_elapsed| format!("health probe timed out after {}s", budget.as_secs()))
}

struct Probed {
    probe: IndexerProbe,
    verdict: ProbeVerdict,
}

impl Probed {
    fn failed<T>(cause: SourceCause, reason: &T) -> Self
    where
        T: Display + ?Sized,
    {
        let reason = redacted_reason(reason);
        Self {
            probe: IndexerProbe::Verdict(ProbeOutcome::Unhealthy(reason.clone())),
            verdict: ProbeVerdict::Failed { cause, reason },
        }
    }

    fn of_error(judge: Judge, url: &str, err: &IndexerError) -> Self {
        match (FailureKind::of(err), judge) {
            (FailureKind::RateLimited { retry_after }, _) => {
                let reason = redacted_reason(err);
                Self {
                    probe: IndexerProbe::RateLimited {
                        reason: reason.clone(),
                        retry_after,
                    },
                    verdict: ProbeVerdict::RateLimited {
                        reason,
                        retry_after,
                    },
                }
            }
            (FailureKind::Cut, Judge::Search) => Self {
                probe: IndexerProbe::Cut {
                    reason: redacted_reason(err),
                },
                verdict: ProbeVerdict::Cut,
            },
            (FailureKind::Cut | FailureKind::TimedOut, _) => {
                Self::failed(timeout_cause(judge), err)
            }
            (FailureKind::Failed(cause), _) => Self {
                probe: IndexerProbe::Verdict(ProbeOutcome::failed(err, refused_locally(err, url))),
                ..Self::failed(cause, err)
            },
        }
    }
}

// A test search's budget derives from the adapter's own timeout, so its timeout is the source's own deadline, as a search dial's is; the health probe reads a timeout as unreachable.
const fn timeout_cause(judge: Judge) -> SourceCause {
    match judge {
        Judge::Search => SourceCause::TimedOut,
        Judge::Probe => SourceCause::Unreachable,
    }
}

async fn health_with_budget<F>(judge: Judge, url: &str, budget: Duration, probe: F) -> Probed
where
    F: Future<Output = Result<Option<CacheStatus>, IndexerError>>,
{
    match within_budget(budget, probe).await {
        Ok(Ok(cache)) => Probed {
            probe: IndexerProbe::Verdict(ProbeOutcome::Healthy),
            verdict: ProbeVerdict::Passed {
                cache: cache.map(service::answer_cache),
            },
        },
        Ok(Err(err)) => Probed::of_error(judge, url, &err),
        Err(reason) => Probed::failed(timeout_cause(judge), &reason),
    }
}

/// Build a live indexer from a stored record and run its health probe.
///
/// The stored URL is checked against `policy` **before** the tracker is built.
pub async fn probe_indexer(record: &IndexerRecord, policy: EgressPolicy) -> IndexerProbe {
    if let Some(refused) = ProbeOutcome::refused_by(&policy, &record.url) {
        return IndexerProbe::Verdict(refused);
    }
    probe_as(record, &policy, Judge::Probe, SearchContext::ApiRequest)
        .await
        .probe
}

async fn probe_as(
    record: &IndexerRecord,
    policy: &EgressPolicy,
    judge: Judge,
    context: SearchContext,
) -> Probed {
    match adapters::tracker_config(record, None, policy)
        .map(|config| build_tracker(record.kind, config))
    {
        Ok(Ok(indexer)) => probe_built(indexer.as_ref(), record, judge, context).await,
        Ok(Err(err)) => Probed::failed(SourceCause::Failed, &err),
        Err(err) => Probed::failed(SourceCause::Failed, &err),
    }
}

async fn probe_built(
    indexer: &dyn Indexer,
    record: &IndexerRecord,
    judge: Judge,
    context: SearchContext,
) -> Probed {
    let budget = probe_budget(judge, record, indexer, context);
    match judge {
        Judge::Probe => {
            health_with_budget(judge, &record.url, budget, async {
                indexer.health().await.map(|()| None)
            })
            .await
        }
        Judge::Search => {
            let request = SearchRequest {
                query: TEST_SEARCH_QUERY.to_owned(),
                categories: indexer.supported_categories().clone(),
                limit: Some(TEST_SEARCH_LIMIT),
                tv: None,
            };
            health_with_budget(judge, &record.url, budget, async {
                indexer.search(request).await.map(|answer| answer.cache)
            })
            .await
        }
    }
}

// A test search gets the budget the fan-out gives the adapter, so a Soulseek
// search, which outlasts the stored timeout, can settle.
fn probe_budget(
    judge: Judge,
    record: &IndexerRecord,
    indexer: &dyn Indexer,
    context: SearchContext,
) -> Duration {
    let timeout = match judge {
        Judge::Probe => record.timeout_secs.map(IndexerTimeout::duration),
        Judge::Search => indexer.request_timeout(),
    };
    fanout_deadline(timeout, context)
}

/// What probing a download client found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientProbe {
    Answers,
    /// The client failed, and cider cannot read its queue.
    NoAnswer {
        /// Why it failed, for the operator.
        reason: String,
        /// Whether only the operator's local-network switch keeps cider from
        /// its address, on this machine or the home network.
        refused_locally: bool,
    },
    /// It failed, though cider reads its queue.
    Faulty {
        /// Why it failed, for the operator.
        reason: String,
    },
}

impl ClientProbe {
    /// What to record of it on the client.
    #[must_use]
    pub fn verdict(&self) -> ClientVerdict {
        match self {
            Self::Answers => ClientVerdict::Healthy,
            Self::NoAnswer { reason, .. } => ClientVerdict::Unread {
                reason: reason.clone(),
            },
            Self::Faulty { reason } => ClientVerdict::Faulty {
                reason: reason.clone(),
            },
        }
    }

    fn no_answer<T>(reason: &T, refused_locally: bool) -> Self
    where
        T: Display + ?Sized,
    {
        Self::NoAnswer {
            reason: redacted_reason(reason),
            refused_locally,
        }
    }
}

/// Probe the download client a stored record describes, built afresh, never cached.
///
/// A URL `policy` refuses is [`ClientProbe::NoAnswer`] in the guard's words
/// and never dialled.
pub async fn probe_download_client(
    record: &DownloadClientRecord,
    policy: EgressPolicy,
    writes: CategoryWrites,
) -> ClientProbe {
    match adapters::download_client_config(record, &policy) {
        Ok(mut config) => {
            config.category_writes = writes;
            match build_download(record.kind, config) {
                Ok(client) => probe_built_client(client.as_ref(), record).await,
                Err(err) => ClientProbe::no_answer(&err, false),
            }
        }
        Err(err) => ClientProbe::no_answer(&err, policy.refuses_as_local(&record.url)),
    }
}

async fn probe_built_client(
    client: &dyn DownloadClient,
    record: &DownloadClientRecord,
) -> ClientProbe {
    let budget = fanout_deadline(None, SearchContext::ApiRequest);
    let deadline = Instant::now() + budget;
    match within_budget(budget, client.health()).await {
        Ok(Ok(())) => ClientProbe::Answers,
        Ok(Err(err)) => {
            tracing::debug!(
                download_client = %record.name,
                error = %redacted_reason(&err),
                "a download client failed its probe"
            );
            let reason = client.endpoint().failure(&err);
            // A refused sign-in refuses the queue too, and asking again would
            // count as a second failed sign-in. No other error says whether the
            // queue reads: an unreadable folder is found before the client is
            // asked anything. So it is read.
            let left = deadline.saturating_duration_since(Instant::now());
            if !matches!(err, DownloadError::AuthFailed { .. })
                && matches!(within_budget(left, client.queue()).await, Ok(Ok(_items)))
            {
                ClientProbe::Faulty { reason }
            } else {
                ClientProbe::NoAnswer {
                    reason,
                    refused_locally: refused_locally(&err, &record.url),
                }
            }
        }
        Err(_elapsed) => ClientProbe::NoAnswer {
            reason: client.endpoint().no_answer(),
            refused_locally: false,
        },
    }
}

/// Probe one slskd as the source and as the download client it is to be, each
/// built afresh, never cached.
///
/// The client finds whatever is wrong with the address and the key, so when it
/// cannot be read the verdict is its own. Otherwise a failure of one of the two
/// alone names which.
pub async fn probe_slskd(
    source: &IndexerRecord,
    client: &DownloadClientRecord,
    policy: EgressPolicy,
) -> ClientProbe {
    let (searches, fetches) = tokio::join!(
        probe_indexer(source, policy.clone()),
        probe_download_client(client, policy, CategoryWrites::Never),
    );
    let source_fault = match searches {
        IndexerProbe::Verdict(outcome) => outcome.reason().map(str::to_owned),
        IndexerProbe::RateLimited { reason, .. } | IndexerProbe::Cut { reason } => Some(reason),
    };
    match (fetches, source_fault) {
        (ClientProbe::Answers, Some(reason)) => ClientProbe::Faulty {
            reason: format!("{AS_A_SOURCE}{reason}"),
        },
        (ClientProbe::Faulty { reason }, None) => ClientProbe::Faulty {
            reason: format!("{AS_A_CLIENT}{reason}"),
        },
        (probe, _) => probe,
    }
}

/// Whether cider reads the queue of the download client a stored record
/// describes, probed afresh and writing nothing.
///
/// # Errors
/// Returns the probe's reason when it does not.
pub async fn download_client_answers(
    record: &DownloadClientRecord,
    policy: EgressPolicy,
) -> Result<(), String> {
    match probe_download_client(record, policy, CategoryWrites::Never).await {
        ClientProbe::Answers | ClientProbe::Faulty { .. } => Ok(()),
        ClientProbe::NoAnswer { reason, .. } => Err(reason),
    }
}

#[cfg(test)]
mod test;
