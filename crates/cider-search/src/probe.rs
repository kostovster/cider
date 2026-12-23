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
    match service::tracker_config(record, None, policy)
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
    match service::download_client_config(record, &policy) {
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::net::IpAddr;
    use std::time::Duration;

    use cider_core::{
        ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, FormLoginCredential,
        IndexerAuth, IndexerTimeout, TrackerKind,
    };
    use cider_http::cache::CacheStatus;
    use cider_http::egress::EgressGuard;
    use cider_http::error::HttpError;
    use cider_indexers::IndexerError;
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{
        DownloadClientRecord, IndexerRecord, IndexerSearchOutcome, IndexerUpdate, Judge,
        NewIndexer, PathMappingPair, ProbeReport, ProbeVerdict, Prober, SearchDial,
        SearchOutcomeKind, SitOut, SitOutChange, SourceCause, Storage,
    };
    use jiff::Timestamp;
    use wiremock::matchers::{self, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use cider_common::settings_validation::EgressPolicy;

    use crate::AdapterCache;
    use crate::orchestrator::{self, SearchContext};
    use crate::service;

    use super::{
        AS_A_CLIENT, AS_A_SOURCE, CategoryWrites, ClientProbe, IndexerProbe, ProbeOutcome, Probed,
        StoredProbe, download_client_answers, probe_download_client, probe_indexer, probe_slskd,
    };

    // Every probe fixture below is a wiremock server on `127.0.0.1`, which the fail-closed default policy refuses — these tests exercise the probe, not the guard, so they carry the operator's opt-in explicitly.
    fn permissive() -> EgressPolicy {
        EgressPolicy::new(true)
    }

    fn probe_budget(
        kind: TrackerKind,
        timeout_secs: Option<u32>,
        judge: Judge,
        context: SearchContext,
    ) -> Duration {
        let record = IndexerRecord {
            timeout_secs: timeout_secs
                .map(|secs| IndexerTimeout::new(secs).expect("a timeout in range")),
            ..indexer_record(kind, "http://indexer.example/")
        };
        let indexer = cider_indexers::build(
            kind,
            service::tracker_config(&record, None, &permissive()).expect("the config builds"),
        )
        .expect("the indexer builds");
        super::probe_budget(judge, &record, indexer.as_ref(), context)
    }

    #[test]
    fn a_soulseek_test_search_gets_the_adapter_s_own_deadline_under_its_context() {
        let own = Some(
            cider_indexers::build(
                TrackerKind::Soulseek,
                service::tracker_config(
                    &indexer_record(TrackerKind::Soulseek, "http://slskd.example/"),
                    None,
                    &permissive(),
                )
                .expect("the config builds"),
            )
            .expect("the slskd adapter builds")
            .request_timeout()
            .expect("slskd names its request timeout"),
        );
        assert_eq!(
            (
                orchestrator::fanout_deadline(own, SearchContext::Background),
                orchestrator::fanout_deadline(own, SearchContext::ApiRequest),
            ),
            (
                probe_budget(
                    TrackerKind::Soulseek,
                    None,
                    Judge::Search,
                    SearchContext::Background
                ),
                probe_budget(
                    TrackerKind::Soulseek,
                    None,
                    Judge::Search,
                    SearchContext::ApiRequest
                ),
            ),
            "a benched slskd's test search runs over the adapter's own request timeout, under \
             the Background ceiling in the loop and the 28 s one for a Test, never the stored \
             timeout's 15 s floor",
        );
        assert!(
            Duration::from_mins(1)
                < probe_budget(
                    TrackerKind::Soulseek,
                    None,
                    Judge::Search,
                    SearchContext::Background
                ),
            "the loop's budget outlasts slskd's 60 s search ceiling",
        );
    }

    #[test]
    fn another_tracker_s_probe_budget_follows_its_stored_timeout() {
        let stored = |secs: Option<i64>| {
            orchestrator::fanout_deadline(
                secs.map(|secs| Duration::from_secs(secs.unsigned_abs())),
                SearchContext::Background,
            )
        };
        assert_eq!(
            vec![
                stored(None),
                stored(Some(25)),
                stored(None),
                stored(Some(25))
            ],
            vec![
                probe_budget(
                    TrackerKind::Newznab,
                    None,
                    Judge::Search,
                    SearchContext::Background
                ),
                probe_budget(
                    TrackerKind::Newznab,
                    Some(25),
                    Judge::Search,
                    SearchContext::Background
                ),
                probe_budget(
                    TrackerKind::Newznab,
                    None,
                    Judge::Probe,
                    SearchContext::Background
                ),
                probe_budget(
                    TrackerKind::Newznab,
                    Some(25),
                    Judge::Probe,
                    SearchContext::Background
                ),
            ],
            "a newznab row's test search and health probe both run over its stored timeout: \
             15 s with none, 28 s with 25 s",
        );
    }

    async fn health_with_budget<F>(judge: Judge, budget: Duration, probe: F) -> Probed
    where
        F: Future<Output = Result<Option<CacheStatus>, IndexerError>>,
    {
        super::health_with_budget(judge, "http://indexer.example/", budget, probe).await
    }

    fn indexer_record(kind: TrackerKind, url: &str) -> IndexerRecord {
        IndexerRecord {
            id: 1,
            name: "probe".to_owned(),
            kind,
            url: url.to_owned(),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())),
            categories: test_util::categories(&[2040]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: 1,
            last_health_check_at: None,
            sit_out: None,
        }
    }

    async fn stored(storage: &Storage, id: i64) -> IndexerRecord {
        storage
            .indexers()
            .by_id(id)
            .await
            .expect("read")
            .expect("the indexer exists")
    }

    async fn probe_stored(storage: &Storage, id: i64, by: Prober) -> StoredProbe {
        super::probe_stored_indexer(
            storage,
            &AdapterCache::with_policy(permissive()),
            &stored(storage, id).await,
            &permissive(),
            by,
        )
        .await
        .expect("the probe is recorded")
    }

    async fn search_outcome(storage: &Storage, id: i64, at: i64, kind: SearchOutcomeKind) {
        storage
            .sit_outs()
            .note_search(
                at,
                &[SearchDial {
                    outcome: IndexerSearchOutcome {
                        indexer_id: id,
                        kind,
                        cache: None,
                        duration: Duration::from_secs(9),
                    },
                    reason: format!("indexer said {}", kind.as_str()),
                    retry_after: None,
                }],
            )
            .await
            .expect("a search is recorded");
    }

    fn cause_of(run: Option<&SitOut>) -> Option<SourceCause> {
        run.map(SitOut::cause)
    }

    fn download_record(kind: DownloadClientKind, url: &str) -> DownloadClientRecord {
        DownloadClientRecord {
            downloads_dir: None,
            id: 1,
            name: "probe".to_owned(),
            kind,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            enabled: true,
            created_at: 1,
            last_health_check_at: None,
            health: None,
            last_error: None,
            unread_since: None,
        }
    }

    #[tokio::test]
    async fn a_challenged_form_login_probes_with_the_challenge_s_detail() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/forum/login.php"))
            .respond_with(
                ResponseTemplate::new(403)
                    .append_header("cf-mitigated", "challenge")
                    .set_body_string("<title>Just a moment...</title>"),
            )
            .mount(&server)
            .await;
        let mut record = indexer_record(TrackerKind::Rutracker, &format!("{}/", server.uri()));
        record.auth = IndexerAuth::FormLogin(FormLoginCredential::new(
            "alice".to_owned(),
            "hunter2".to_owned(),
        ));
        let IndexerProbe::Verdict(outcome) = probe_indexer(&record, permissive()).await else {
            panic!("a challenge is no rate limit");
        };
        assert_eq!(
            Some("indexer behind a bot challenge (403 Forbidden)"),
            outcome.reason(),
            "a challenged login probes with the challenge's detail"
        );
    }

    #[tokio::test]
    async fn a_stored_challenged_form_login_sits_out_six_hours_as_challenged() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/forum/login.php"))
            .respond_with(
                ResponseTemplate::new(403)
                    .append_header("cf-mitigated", "challenge")
                    .set_body_string("<title>Just a moment...</title>"),
            )
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::FormLogin(FormLoginCredential::new(
                    "alice".to_owned(),
                    "hunter2".to_owned(),
                )),
                ..test_util::new_indexer(
                    "RuTracker",
                    TrackerKind::Rutracker,
                    &format!("{}/", server.uri()),
                    &[2040],
                )
            })
            .await
            .expect("create")
            .id;

        let probed = probe_stored(&storage, id, Prober::Loop).await;
        let run = stored(&storage, id).await.sit_out.expect("a run");

        assert_eq!(
            (
                SitOutChange::Began(SourceCause::Challenged),
                (SourceCause::Challenged, Judge::Probe, 21_600)
            ),
            (
                probed.change,
                (run.cause(), run.judge(), run.until() - run.since())
            ),
        );
    }

    #[tokio::test]
    async fn newznab_caps_ok_probes_healthy() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
            )
            .mount(&server)
            .await;
        let record = indexer_record(TrackerKind::Newznab, &format!("{}/api", server.uri()));
        assert_eq!(
            IndexerProbe::Verdict(ProbeOutcome::Healthy),
            probe_indexer(&record, permissive()).await
        );
    }

    async fn benched_indexer(storage: &Storage, url: String) -> i64 {
        let id = storage
            .indexers()
            .create(&test_util::new_indexer(
                "slow",
                TrackerKind::Newznab,
                &url,
                &[2040],
            ))
            .await
            .expect("create")
            .id;
        let now = Timestamp::now().as_second();
        for searched_at in [now - 30, now - 20, now - 10] {
            search_outcome(storage, id, searched_at, SearchOutcomeKind::TimedOut).await;
        }
        id
    }

    #[tokio::test]
    async fn a_test_of_a_benched_indexer_whose_test_search_fails_keeps_it_out_for_its_reason() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#,
            ))
            .expect(1)
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = benched_indexer(&storage, format!("{}/api", server.uri())).await;

        let probed = probe_stored(&storage, id, Prober::Operator).await;
        let record = stored(&storage, id).await;

        assert_eq!(
            (
                IndexerProbe::Verdict(ProbeOutcome::Unhealthy(
                    "indexer error: the indexer answered error 100: Incorrect user credentials"
                        .to_owned()
                )),
                SitOutChange::Grew {
                    from: SourceCause::TimedOut,
                    to: SourceCause::Failed
                },
                true,
            ),
            (
                probed.probe,
                probed.change,
                record.sits_out_default_search(Timestamp::now().as_second()),
            ),
            "the Test's failed test search turns the run to its own reason, and it stays out",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_test_search_that_times_out_keeps_a_run_of_timeouts_a_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>")
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = benched_indexer(&storage, format!("{}/api", server.uri())).await;
        sqlx::query("UPDATE indexers SET timeout_secs = 1 WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("the row times out after a second");

        let probed = probe_stored(&storage, id, Prober::Operator).await;

        assert_eq!(
            SitOutChange::Grew {
                from: SourceCause::TimedOut,
                to: SourceCause::TimedOut,
            },
            probed.change,
            "a test search that times out is one more timeout, so the run stays a run of \
             timeouts",
        );
    }

    #[tokio::test]
    async fn a_cut_test_search_answers_a_cut_not_an_unhealthy_verdict() {
        let probed = health_with_budget(Judge::Search, Duration::from_secs(96), async {
            Err(IndexerError::TurnTimedOut)
        })
        .await;

        assert_eq!(
            IndexerProbe::Cut {
                reason: IndexerError::TurnTimedOut.to_string(),
            },
            probed.probe,
            "a test search cider's own queue cut is a cut, never an unhealthy verdict",
        );
    }

    #[tokio::test]
    async fn a_test_search_cut_at_cider_s_own_queue_records_a_cut_and_moves_no_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, "http://slskd.example/".to_owned()).await;
        sqlx::query("UPDATE indexers SET kind = 'soulseek', categories = '[]' WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("the row is an slskd");
        let now = Timestamp::now().as_second();
        for at in [now - 30, now - 20, now - 10] {
            search_outcome(&storage, id, at, SearchOutcomeKind::Failed).await;
        }
        let run = stored(&storage, id).await.sit_out;

        let verdict = health_with_budget(Judge::Search, Duration::from_secs(96), async {
            Err(IndexerError::TurnTimedOut)
        })
        .await
        .verdict;
        let change = storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: now,
                by: Prober::Loop,
                judge: Judge::Search,
                duration: Duration::from_secs(96),
                verdict,
            })
            .await
            .expect("the probe is recorded");
        let newest: (String, String) = sqlx::query_as(
            "SELECT outcome, via FROM indexer_search_outcome WHERE indexer_id = ?1
              ORDER BY id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_one(storage.pool().read())
        .await
        .expect("the probe's outcome");

        assert_eq!(
            (
                SitOutChange::Unchanged,
                run,
                ("cut".to_owned(), "probe".to_owned())
            ),
            (change, stored(&storage, id).await.sit_out, newest),
            "a loop test search that waited out its turn at slskd is cider's limit: it records \
             a cut and neither ends nor grows the run",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_health_probe_s_timeout_reads_unreachable_and_a_test_search_s_a_timeout() {
        let cause = async |judge, timed_out: bool| {
            let probed = if timed_out {
                health_with_budget(judge, Duration::from_secs(15), async {
                    Err(IndexerError::Unreachable {
                        source: HttpError::Timeout,
                    })
                })
                .await
            } else {
                health_with_budget(judge, Duration::from_secs(15), std::future::pending()).await
            };
            match probed.verdict {
                ProbeVerdict::Failed { cause, .. } => cause,
                other => panic!("expected a failed verdict, got {other:?}"),
            }
        };

        assert_eq!(
            [
                SourceCause::Unreachable,
                SourceCause::Unreachable,
                SourceCause::TimedOut,
                SourceCause::TimedOut,
            ],
            [
                cause(Judge::Probe, true).await,
                cause(Judge::Probe, false).await,
                cause(Judge::Search, true).await,
                cause(Judge::Search, false).await,
            ],
            "the health probe's own timeout and its budget's elapse read unreachable; a test \
             search's read a timeout, as a search dial's do",
        );
    }

    async fn caps_answering(template: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(template)
            .mount(&server)
            .await;
        server
    }

    async fn indexer_failing_searches(storage: &Storage, url: String) -> i64 {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "failing",
                TrackerKind::Newznab,
                &url,
                &[2040],
            ))
            .await
            .expect("create")
            .id
    }

    #[tokio::test]
    async fn a_passing_probe_leaves_avg_search_ms_and_last_search_at_to_the_searches() {
        let server = caps_answering(
            ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
        )
        .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, format!("{}/api", server.uri())).await;
        let now = Timestamp::now().as_second();
        let last_search = now - 500;
        for (at, kind) in [
            (now - 1_000, SearchOutcomeKind::Answered),
            (last_search, SearchOutcomeKind::Failed),
        ] {
            search_outcome(&storage, id, at, kind).await;
        }

        probe_stored(&storage, id, Prober::Operator).await;

        let outcomes = storage.indexer_search_outcomes();
        let last_search_at = outcomes
            .last_searched_at()
            .await
            .expect("last")
            .get(&id)
            .copied();
        let avg_search_ms = outcomes
            .answer_times(now - 3_600)
            .await
            .expect("avg")
            .get(&id)
            .copied();
        assert_eq!(
            (Some(last_search), Some(9_000)),
            (last_search_at, avg_search_ms),
            "the probe is no search: the last search and the answered searches' mean stay the \
             searches'",
        );
    }

    #[tokio::test]
    async fn timeouts_before_a_passing_probe_still_count_toward_a_run() {
        let server = caps_answering(
            ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
        )
        .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, format!("{}/api", server.uri())).await;
        let now = Timestamp::now().as_second();
        search_outcome(&storage, id, now - 30, SearchOutcomeKind::TimedOut).await;
        search_outcome(&storage, id, now - 20, SearchOutcomeKind::TimedOut).await;

        let probed = probe_stored(&storage, id, Prober::Loop).await;
        search_outcome(&storage, id, now - 10, SearchOutcomeKind::TimedOut).await;

        assert_eq!(
            (
                IndexerProbe::Verdict(ProbeOutcome::Healthy),
                Some(SourceCause::TimedOut)
            ),
            (
                probed.probe,
                cause_of(stored(&storage, id).await.sit_out.as_ref())
            ),
            "a passing probe of a row with no run counts no search, so the third timeout \
             starts a run",
        );
    }

    #[tokio::test]
    async fn a_passing_loop_probe_leaves_a_rate_limit_whole_and_a_test_ends_it() {
        let server = caps_answering(
            ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>"),
            )
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, format!("{}/api", server.uri())).await;
        let now = Timestamp::now().as_second();
        search_outcome(&storage, id, now, SearchOutcomeKind::RateLimited).await;
        search_outcome(&storage, id, now + 1, SearchOutcomeKind::RateLimited).await;
        let limited = stored(&storage, id).await.sit_out;

        let looped = probe_stored(&storage, id, Prober::Loop).await;
        let kept = stored(&storage, id).await.sit_out;
        let tested = probe_stored(&storage, id, Prober::Operator).await;

        assert_eq!(
            (
                (SitOutChange::Unchanged, limited.clone()),
                (SitOutChange::Ended, None),
                Some(2),
            ),
            (
                (looped.change, kept),
                (tested.change, stored(&storage, id).await.sit_out),
                limited.map(|run| run.strikes().get()),
            ),
            "a probe the cache answers never ends a rate limit nor resets its strikes; the \
             operator's Test does",
        );
    }

    #[tokio::test]
    async fn a_rate_limited_probe_starts_a_run_for_the_site_s_wait() {
        let server =
            caps_answering(ResponseTemplate::new(429).insert_header("Retry-After", "300")).await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, format!("{}/api", server.uri())).await;

        let before = Timestamp::now().as_second();
        let probed = probe_stored(&storage, id, Prober::Operator).await;
        let after = Timestamp::now().as_second();

        assert_eq!(
            (
                IndexerProbe::RateLimited {
                    reason: "indexer rate limited".to_owned(),
                    retry_after: Some(Duration::from_mins(5)),
                },
                SitOutChange::Began(SourceCause::RateLimited)
            ),
            (probed.probe, probed.change),
            "a rate-limited probe starts a rate limit",
        );
        let run = stored(&storage, id).await.sit_out.expect("a run");
        assert!(
            (before..=after).contains(&run.since())
                && (before + 300..=after + 300).contains(&run.until()),
            "{run:?}"
        );
    }

    #[tokio::test]
    async fn a_blocked_url_is_never_dialled_and_its_probe_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = indexer_failing_searches(&storage, "http://127.0.0.1:1/api".to_owned()).await;
        let record = stored(&storage, id).await;

        let probed = super::probe_stored_indexer(
            &storage,
            &AdapterCache::with_policy(EgressPolicy::new(false)),
            &record,
            &EgressPolicy::new(false),
            Prober::Operator,
        )
        .await
        .expect("the probe answers");

        assert_eq!(
            (SitOutChange::Unchanged, record),
            (probed.change, stored(&storage, id).await),
            "the guard's verdict is answered and nothing is recorded",
        );
    }

    async fn benched_slskd(
        storage: &Storage,
        searches: u64,
        health_reads: u64,
    ) -> (MockServer, i64) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201))
            .expect(searches)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(matchers::path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "search",
                "isComplete": true,
                "responses": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(matchers::path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "server": {"state": "Connected, LoggedIn", "isConnected": true, "isLoggedIn": true}
            })))
            .expect(health_reads)
            .mount(&server)
            .await;
        let id = benched_indexer(storage, server.uri()).await;
        sqlx::query("UPDATE indexers SET kind = 'soulseek', categories = '[]' WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("the row is an slskd");
        (server, id)
    }

    #[tokio::test]
    async fn the_loop_tests_a_benched_slskd_by_a_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (server, id) = benched_slskd(&storage, 1, 0).await;

        let probed = probe_stored(&storage, id, Prober::Loop).await;

        assert_eq!(
            IndexerProbe::Verdict(ProbeOutcome::Healthy),
            probed.probe,
            "the loop tests a benched slskd by a search, whose answer passes it",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_test_of_a_benched_slskd_reads_its_login_and_its_pass_ends_the_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (server, id) = benched_slskd(&storage, 0, 1).await;

        let probed = probe_stored(&storage, id, Prober::Operator).await;

        assert_eq!(
            (
                IndexerProbe::Verdict(ProbeOutcome::Healthy),
                SitOutChange::Ended,
                None
            ),
            (
                probed.probe,
                probed.change,
                stored(&storage, id).await.sit_out
            ),
            "a Soulseek search outlasts the API's limit, so the Test checks slskd's login, \
             and its pass readmits slskd",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_disabled_benched_indexer_is_tested_by_a_search_not_its_health_probe() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "caps"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("<?xml version=\"1.0\"?><caps></caps>"),
            )
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<?xml version=\"1.0\"?><rss><channel></channel></rss>"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = benched_indexer(&storage, format!("{}/api", server.uri())).await;
        let enabled = |enabled| IndexerUpdate {
            enabled: Some(enabled),
            ..IndexerUpdate::default()
        };
        storage
            .indexers()
            .update(id, &enabled(false), 1_000)
            .await
            .expect("disable");

        let probed = probe_stored(&storage, id, Prober::Operator).await;

        assert_eq!(
            (IndexerProbe::Verdict(ProbeOutcome::Healthy), None),
            (probed.probe, stored(&storage, id).await.sit_out),
            "a disabled benched indexer is tested by a search, and its pass ends the run",
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn unhealthy_reason_redacts_the_apikey_bearing_url() {
        const SECRET: &str = "supersecretapikey";
        let mut record = indexer_record(TrackerKind::Newznab, "http://127.0.0.1:1/api");
        record.auth = IndexerAuth::ApiKey(ApiKeyCredential::new(SECRET.to_owned()));
        match probe_indexer(&record, permissive()).await {
            IndexerProbe::Verdict(ProbeOutcome::Unhealthy(reason)) => assert!(
                !reason.contains(SECRET),
                "probe reason must not carry the apikey: {reason}"
            ),
            other => panic!("expected Unhealthy, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hanging_health_probe_times_out_unhealthy() {
        // A hanging tracker must yield a recorded Unhealthy outcome
        // within the probe's own budget, never ride the 30s router layer.
        let budget = probe_budget(
            TrackerKind::Newznab,
            None,
            Judge::Probe,
            SearchContext::ApiRequest,
        );
        match health_with_budget(Judge::Probe, budget, std::future::pending())
            .await
            .probe
        {
            IndexerProbe::Verdict(ProbeOutcome::Unhealthy(reason)) => assert!(
                reason.contains("timed out"),
                "timeout reason should name the budget: {reason}"
            ),
            other => panic!("expected Unhealthy, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn probe_budget_tracks_the_indexer_timeout() {
        // The probe budget is derived from the per-indexer timeout via
        // the same helper the search fan-out uses, so an indexer whose good path
        // exceeds the 15s floor (apibay/The Pirate Bay at ~24s, timeout_secs=25)
        // is probed under its full derived budget (28s).
        let budget = |timeout_secs| {
            probe_budget(
                TrackerKind::Newznab,
                timeout_secs,
                Judge::Probe,
                SearchContext::ApiRequest,
            )
        };
        match health_with_budget(Judge::Probe, budget(Some(25)), std::future::pending())
            .await
            .probe
        {
            IndexerProbe::Verdict(ProbeOutcome::Unhealthy(reason)) => assert!(
                reason.contains("28s"),
                "timeout reason should name the derived 28s budget: {reason}"
            ),
            other => panic!("expected Unhealthy, got {other:?}"),
        }
        // No configured timeout falls back to the 15s floor.
        match health_with_budget(Judge::Probe, budget(None), std::future::pending())
            .await
            .probe
        {
            IndexerProbe::Verdict(ProbeOutcome::Unhealthy(reason)) => assert!(
                reason.contains("15s"),
                "a no-timeout probe should name the 15s floor: {reason}"
            ),
            other => panic!("expected Unhealthy, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn qbit_version_ok_probes_healthy() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
            .mount(&server)
            .await;
        let record = download_record(DownloadClientKind::Qbittorrent, &server.uri());
        assert_eq!(
            ClientProbe::Answers,
            probe_download_client(&record, permissive(), CategoryWrites::Never).await
        );
    }

    #[tokio::test]
    async fn a_qbittorrent_probe_is_unchanged() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
            .expect(1)
            .mount(&server)
            .await;
        let record = download_record(DownloadClientKind::Qbittorrent, &server.uri());

        assert_eq!(
            ClientProbe::Answers,
            probe_download_client(&record, permissive(), CategoryWrites::CreateWhenMissing).await,
            "a category map changes nothing for qBittorrent"
        );
        assert_eq!(
            1,
            server.received_requests().await.expect("recorded").len(),
            "the probe reads qBittorrent once"
        );
    }

    #[tokio::test]
    async fn a_saved_sabnzbd_probe_creates_the_cider_category() {
        let server = sabnzbd_without_the_category(1).await;

        assert_eq!(
            ClientProbe::Answers,
            probe_download_client(
                &sabnzbd_record(&server.uri()),
                permissive(),
                CategoryWrites::CreateWhenMissing
            )
            .await,
            "a saved SABnzbd probe passes once it made the category"
        );
    }

    #[tokio::test]
    async fn an_unsaved_sabnzbd_probe_writes_nothing() {
        let server = sabnzbd_without_the_category(0).await;

        assert_eq!(
            ClientProbe::Answers,
            probe_download_client(
                &sabnzbd_record(&server.uri()),
                permissive(),
                CategoryWrites::Never
            )
            .await,
            "an unsaved SABnzbd probe passes without writing"
        );
    }

    #[tokio::test]
    async fn a_soulseek_probe_reads_its_downloads_directory_through_the_path_mappings() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "server": {"state": "Connected, LoggedIn", "isConnected": true, "isLoggedIn": true}
            })))
            .mount(&server)
            .await;
        let host_dir = tempfile::tempdir().expect("host directory");
        std::fs::create_dir(host_dir.path().join("downloads")).expect("host downloads directory");
        let record = DownloadClientRecord {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("slskd-key".to_owned()),
            downloads_dir: Some("/cider-probe-container/downloads".to_owned()),
            path_mappings: vec![PathMappingPair {
                remote: "/cider-probe-container".to_owned(),
                local: host_dir.path().display().to_string(),
            }],
            ..download_record(DownloadClientKind::Soulseek, &server.uri())
        };

        assert_eq!(
            ClientProbe::Answers,
            probe_download_client(&record, permissive(), CategoryWrites::Never).await,
            "the container's downloads directory is read where the mapping puts it on the host"
        );
    }

    async fn slskd_reading(state: &str, transfers: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "server": {
                    "state": state,
                    "isConnected": state.starts_with("Connected"),
                    "isLoggedIn": state.ends_with("LoggedIn"),
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(transfers)
            .mount(&server)
            .await;
        server
    }

    fn slskd_record(url: &str, downloads_dir: &str) -> DownloadClientRecord {
        DownloadClientRecord {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("slskd-key".to_owned()),
            downloads_dir: Some(downloads_dir.to_owned()),
            ..download_record(DownloadClientKind::Soulseek, url)
        }
    }

    fn no_transfers() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
    }

    #[tokio::test]
    async fn a_soulseek_probe_off_the_soulseek_network_is_a_fault_naming_the_state() {
        let server = slskd_reading("Disconnecting", no_transfers()).await;
        let downloads = tempfile::tempdir().expect("downloads directory");
        let record = slskd_record(&server.uri(), &downloads.path().display().to_string());

        assert_eq!(
            ClientProbe::Faulty {
                reason: "download client error: slskd is not logged in to the Soulseek network \
                         (its server state is Disconnecting)"
                    .to_owned()
            },
            probe_download_client(&record, permissive(), CategoryWrites::Never).await,
            "the /test verdict names the state of an slskd whose queue still reads"
        );
    }

    #[tokio::test]
    async fn a_probe_of_both_halves_of_an_slskd_names_the_one_that_failed_alone() {
        let up = slskd_reading("Connected, LoggedIn", no_transfers()).await;
        let off = slskd_reading("Disconnecting", no_transfers()).await;
        let folder = tempfile::tempdir().expect("downloads directory");
        let readable = folder.path().display().to_string();
        let gone = folder.path().join("gone").display().to_string();
        let mut seen = Vec::new();
        for (source, client, downloads) in [
            (&up, &up, &readable),
            (&off, &up, &readable),
            (&up, &up, &gone),
            (&off, &off, &readable),
        ] {
            let probe = probe_slskd(
                &indexer_record(TrackerKind::Soulseek, &source.uri()),
                &slskd_record(&client.uri(), downloads),
                permissive(),
            )
            .await;
            seen.push(match probe {
                ClientProbe::Answers => "answers",
                ClientProbe::Faulty { reason } if reason.starts_with(AS_A_SOURCE) => "source",
                ClientProbe::Faulty { reason } if reason.starts_with(AS_A_CLIENT) => "client",
                ClientProbe::Faulty { .. } => "both",
                ClientProbe::NoAnswer { .. } => "no answer",
            });
        }
        assert_eq!(vec!["answers", "source", "client", "both"], seen);
    }

    #[tokio::test]
    async fn a_probe_tells_no_answer_from_a_fault() {
        let refused_login = MockServer::start().await;
        Mock::given(matchers::any())
            .respond_with(ResponseTemplate::new(401))
            .mount(&refused_login)
            .await;
        let too_old = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(200).set_body_string("2.9.3"))
            .mount(&too_old)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(no_transfers())
            .mount(&too_old)
            .await;
        let logged_in = slskd_reading("Connected, LoggedIn", no_transfers()).await;
        let refusing = slskd_reading("Connected, LoggedIn", ResponseTemplate::new(401)).await;
        let nowhere = "/cider-probe-no-such-folder";
        let cases = [
            (
                "nothing listens",
                download_record(DownloadClientKind::Qbittorrent, "http://127.0.0.1:1"),
                false,
            ),
            (
                "the login is refused",
                download_record(DownloadClientKind::Qbittorrent, &refused_login.uri()),
                false,
            ),
            (
                "the version is too old",
                download_record(DownloadClientKind::Qbittorrent, &too_old.uri()),
                true,
            ),
            (
                "the downloads folder does not read",
                slskd_record(&logged_in.uri(), nowhere),
                true,
            ),
            (
                "neither the folder nor the queue reads",
                slskd_record(&refusing.uri(), nowhere),
                false,
            ),
        ];

        let mut told = Vec::new();
        for (case, record, _answers) in &cases {
            let probe = probe_download_client(record, permissive(), CategoryWrites::Never).await;
            let answers = match probe {
                ClientProbe::Answers => panic!("{case}: the probe must fail"),
                ClientProbe::NoAnswer { .. } => false,
                ClientProbe::Faulty { .. } => true,
            };
            let deletes_past = download_client_answers(record, permissive()).await.is_err();
            told.push((*case, answers, deletes_past));
        }

        assert_eq!(
            cases
                .iter()
                .map(|(case, _record, answers)| (*case, *answers, !answers))
                .collect::<Vec<_>>(),
            told,
            "a failed Test is a fault only where the queue still reads, and only a client whose \
             queue does not read is deleted past its open grabs"
        );
    }

    #[tokio::test]
    async fn one_test_with_a_wrong_password_signs_in_once() {
        for refusal in [
            ResponseTemplate::new(200).set_body_string("Fails."),
            ResponseTemplate::new(401),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/api/v2/auth/login"))
                .and(matchers::body_string_contains("username=admin"))
                .and(matchers::body_string_contains("password=wrong"))
                .respond_with(refusal)
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(403))
                .mount(&server)
                .await;
            let record = DownloadClientRecord {
                auth_kind: DownloadClientAuthKind::Password,
                username: Some("admin".to_owned()),
                password: Some("wrong".to_owned()),
                ..download_record(DownloadClientKind::Qbittorrent, &server.uri())
            };

            let probe = probe_download_client(&record, permissive(), CategoryWrites::Never).await;

            assert!(
                matches!(probe, ClientProbe::NoAnswer { .. }),
                "a client that refuses the login does not serve its queue: {probe:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_sabnzbd_that_refuses_only_the_category_is_a_fault() {
        let server = MockServer::start().await;
        Mock::given(query_param("mode", "queue"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"queue": {"paused": false, "noofslots_total": 0, "slots": []}}
            )))
            .mount(&server)
            .await;
        Mock::given(query_param("mode", "history"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"history": {"noofslots": 0, "slots": []}}
            )))
            .mount(&server)
            .await;
        Mock::given(query_param("mode", "get_cats"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"categories": ["*", "movies"]})),
            )
            .mount(&server)
            .await;
        Mock::given(query_param("mode", "set_config"))
            .respond_with(
                ResponseTemplate::new(403).set_body_string("External internet access denied"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let probe = probe_download_client(
            &sabnzbd_record(&server.uri()),
            permissive(),
            CategoryWrites::CreateWhenMissing,
        )
        .await;

        assert!(
            matches!(probe, ClientProbe::Faulty { .. }),
            "its queue reads, so its downloads are not lost to cider: {probe:?}"
        );
    }

    #[tokio::test]
    async fn a_blocked_download_client_url_is_reported_unhealthy_without_being_dialled() {
        // 127.0.0.1:1 is reliably refused, so a probe that actually dialled would
        // report a connection error. The egress reason instead proves the guard
        // short-circuited before the client was built.
        let record = download_record(DownloadClientKind::Qbittorrent, "http://127.0.0.1:1");
        assert_eq!(
            ClientProbe::NoAnswer {
                reason: "download-client url host must not be a loopback or private address \
                         unless Allow local-network addresses is turned on in Settings → Network"
                    .to_owned(),
                refused_locally: true,
            },
            probe_download_client(&record, EgressPolicy::new(false), CategoryWrites::Never).await,
            "the probe reports the egress guard's own wording, not a dial failure",
        );
    }

    #[tokio::test]
    async fn a_blocked_indexer_url_is_reported_unhealthy_without_being_dialled() {
        let record = indexer_record(TrackerKind::Newznab, "http://127.0.0.1:1/api");
        match probe_indexer(&record, EgressPolicy::new(false)).await {
            IndexerProbe::Verdict(ProbeOutcome::LocalNetworkRefused(reason)) => assert_eq!(
                "indexer url host must not be a loopback or private address unless \
                 Allow local-network addresses is turned on in Settings → Network",
                reason,
                "the probe reports the egress guard's own wording, not a dial failure",
            ),
            other => panic!("expected the local network's refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn every_client_kind_tells_another_program_from_its_own() {
        let other = MockServer::start().await;
        Mock::given(matchers::any())
            .respond_with(ResponseTemplate::new(404))
            .mount(&other)
            .await;
        let downloads = tempfile::tempdir().expect("downloads directory");
        for kind in DownloadClientKind::ALL {
            let record = DownloadClientRecord {
                auth_kind: kind.auth_kinds()[0],
                username: Some("alice".to_owned()),
                password: Some("hunter2".to_owned()),
                downloads_dir: Some(downloads.path().display().to_string()),
                ..download_record(kind, &other.uri())
            };
            assert_eq!(
                ClientProbe::NoAnswer {
                    reason: format!(
                        "{} answers, but it is not {}. If cider runs in Docker, use the server's \
                         network address.",
                        other.address(),
                        kind.product_name()
                    ),
                    refused_locally: false,
                },
                probe_download_client(&record, permissive(), CategoryWrites::Never).await,
                "a {kind:?} client names the program that is not there"
            );
        }
    }

    // Refused in every case: with the switch off, or for good.
    const TYPED_ADDRESSES: [(&str, bool, bool); 11] = [
        ("http://192.168.1.20:8080/", false, true),
        ("http://localhost:8080/", false, true),
        ("http://[::ffff:10.0.0.5]:8080/", false, true),
        ("http://[fd00::1]:8080/", false, true),
        ("http://169.254.169.254/", false, false),
        ("http://169.254.169.254/", true, false),
        ("http://[::ffff:169.254.169.254]/", false, false),
        ("http://[::ffff:169.254.169.254]/", true, false),
        ("http://[fe80::1]/", true, false),
        ("http://0.0.0.0:8080/", false, false),
        ("not a url", false, false),
    ];

    const RESOLVED_ADDRESSES: [(&[&str], bool); 6] = [
        (&["192.168.1.20"], true),
        (&["127.0.0.1", "::1"], true),
        (&["93.184.216.34", "172.18.0.3"], true),
        (&["169.254.169.254"], false),
        (&["172.18.0.3", "169.254.169.254"], false),
        (&["::ffff:169.254.169.254"], false),
    ];

    const NAMED_URL: &str = "http://server.example:8080/";

    fn guard_resolving_to(addresses: &[&str]) -> EgressGuard {
        let addresses: Vec<IpAddr> = addresses
            .iter()
            .map(|address| address.parse().expect("a literal address parses"))
            .collect();
        EgressGuard::for_policy(EgressPolicy::new(false), "server url").with_lookup(move |_name| {
            let addresses = addresses.clone();
            Box::pin(async move { Ok(addresses) })
        })
    }

    fn is_local(probe: &IndexerProbe) -> bool {
        match probe {
            IndexerProbe::Verdict(ProbeOutcome::LocalNetworkRefused(_)) => true,
            IndexerProbe::Verdict(ProbeOutcome::Unhealthy(_)) => false,
            other => panic!("a refused address fails the probe, got {other:?}"),
        }
    }

    fn is_local_client(probe: &ClientProbe) -> bool {
        match probe {
            ClientProbe::NoAnswer {
                refused_locally, ..
            } => *refused_locally,
            other => panic!("a refused address gives no answer, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_typed_address_is_local_only_where_the_switch_alone_refuses_it() {
        for (url, allow_private, expected) in TYPED_ADDRESSES {
            let policy = || EgressPolicy::new(allow_private);
            let indexer = probe_indexer(&indexer_record(TrackerKind::Newznab, url), policy()).await;
            let client = probe_download_client(
                &download_record(DownloadClientKind::Qbittorrent, url),
                policy(),
                CategoryWrites::Never,
            )
            .await;
            assert_eq!(
                (expected, expected),
                (is_local(&indexer), is_local_client(&client)),
                "{url}, switch on: {allow_private}",
            );
        }
    }

    #[tokio::test]
    async fn a_name_is_local_only_where_every_refused_address_is_for_every_indexer_kind() {
        for kind in TrackerKind::ALL {
            let auth = match kind {
                TrackerKind::Newznab | TrackerKind::Torznab | TrackerKind::Soulseek => {
                    IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned()))
                }
                TrackerKind::Rutracker => IndexerAuth::FormLogin(FormLoginCredential::new(
                    "alice".to_owned(),
                    "hunter2".to_owned(),
                )),
                TrackerKind::ThePirateBay | TrackerKind::InternetArchive => IndexerAuth::None,
            };
            let record = IndexerRecord {
                auth,
                ..indexer_record(kind, NAMED_URL)
            };
            for (addresses, expected) in RESOLVED_ADDRESSES {
                let mut config =
                    service::tracker_config(&record, None, &EgressPolicy::new(false)).expect("url");
                config.egress = guard_resolving_to(addresses);
                let indexer = cider_indexers::build(kind, config).expect("the indexer builds");
                let probed = super::probe_built(
                    indexer.as_ref(),
                    &record,
                    Judge::Probe,
                    SearchContext::ApiRequest,
                )
                .await;
                assert_eq!(
                    expected,
                    is_local(&probed.probe),
                    "{kind:?} at {addresses:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_name_is_local_only_where_every_refused_address_is_for_every_client_kind() {
        let downloads = tempfile::tempdir().expect("downloads directory");
        for kind in DownloadClientKind::ALL {
            let record = DownloadClientRecord {
                auth_kind: kind.auth_kinds()[0],
                username: Some("alice".to_owned()),
                password: Some("hunter2".to_owned()),
                downloads_dir: Some(downloads.path().display().to_string()),
                ..download_record(kind, NAMED_URL)
            };
            for (addresses, expected) in RESOLVED_ADDRESSES {
                let mut config =
                    service::download_client_config(&record, &EgressPolicy::new(false))
                        .expect("a name is left to its resolution");
                config.egress = guard_resolving_to(addresses);
                let client = cider_download::build(kind, config).expect("the client builds");
                let probe = super::probe_built_client(client.as_ref(), &record).await;
                assert_eq!(
                    expected,
                    is_local_client(&probe),
                    "{kind:?} at {addresses:?}"
                );
            }
        }
    }

    async fn sabnzbd_without_the_category(creations: u64) -> MockServer {
        let server = MockServer::start().await;
        // Assembled: SABnzbd's replies to the probe's reads and its write.
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "queue"))
            .and(query_param("apikey", "sab-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"queue": {"paused": false, "noofslots_total": 0, "slots": []}}
            )))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "get_cats"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"categories": ["*", "movies"]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("mode", "set_config"))
            .and(query_param("name", "cider"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"config": {"categories": [{"name": "cider"}]}}
            )))
            .expect(creations)
            .mount(&server)
            .await;
        server
    }

    fn sabnzbd_record(url: &str) -> DownloadClientRecord {
        DownloadClientRecord {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("sab-key".to_owned()),
            ..download_record(DownloadClientKind::Sabnzbd, url)
        }
    }
}
