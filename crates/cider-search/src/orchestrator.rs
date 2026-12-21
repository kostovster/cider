//! Category-routed parallel search across injected indexers.
//!
//! The orchestrator composes the [`Indexer`] trait only — it never names a
//! concrete adapter. Indexer instances are injected at
//! construction.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use tokio::task::{Id as TaskId, JoinError, JoinSet};
use tokio::time::Instant;
use tokio::time::error::Elapsed;

use cider_common::redact;
use cider_common::redact::redact_url_for_display;
use cider_core::{AudioCodec, LanguageCode, QualityProfile, QualityTier, TargetTitles};
use cider_http::cache::CacheStatus;
use cider_http::error::HttpError;
use cider_indexers::{
    Indexer, IndexerCategory, IndexerError, IndexerId, Release, SearchAnswer, SearchRequest,
    TvSearch,
};
use cider_parser::ParsedRelease;
use cider_storage::SourceCause;

use crate::release_order::ReleaseOrder;
use crate::scoring::{
    MarkerScope, MatchScore, ReleaseSignals, TierSource, UnmatchedReason, release_tier, score,
    unmatched_reason,
};

// A call exceeding its deadline is recorded as a failure and does not abort the overall search.
const FANOUT_DEADLINE_MIN: Duration = Duration::from_secs(15);
// Must stay below cider-api's 30 s `REQUEST_TIMEOUT_SECS` (no compile-time
// link): one hanging indexer must not let the router's time limit answer the
// whole search with a 503 before the healthy indexers' partial results return.
const FANOUT_DEADLINE_MAX: Duration = Duration::from_secs(28);
// Slack added over an indexer's own HTTP timeout so the client's per-request timeout fires first (yielding a proper, redacted [`IndexerError`]) rather than the fan-out deadline cutting it off as an opaque elapsed error.
const FANOUT_DEADLINE_MARGIN: Duration = Duration::from_secs(3);
// No router time limit bounds a background tick, so a slow indexer (Soulseek
// settles over about 60 s) honours its own timeout; the cap only bounds a
// pathological stored one.
const FANOUT_DEADLINE_BACKGROUND_MAX: Duration = Duration::from_mins(2);

/// The per-indexer deadline ceiling a search fan-out runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchContext {
    /// A ceiling below the API's request time limit.
    ApiRequest,
    /// A ceiling well above the API's request time limit.
    Background,
}

/// The fan-out deadline for an indexer with HTTP `timeout` under `context`: the
/// timeout plus a small margin, clamped between a floor (also the deadline of an
/// indexer with no timeout) and the context's ceiling.
pub fn fanout_deadline(timeout: Option<Duration>, context: SearchContext) -> Duration {
    let ceiling = match context {
        SearchContext::ApiRequest => FANOUT_DEADLINE_MAX,
        SearchContext::Background => FANOUT_DEADLINE_BACKGROUND_MAX,
    };
    timeout.map_or(FANOUT_DEADLINE_MIN, |timeout| {
        timeout
            .saturating_add(FANOUT_DEADLINE_MARGIN)
            .clamp(FANOUT_DEADLINE_MIN, ceiling)
    })
}

/// A high-level search the orchestrator routes to matching indexers.
///
/// Pure data-transfer type; the caller constructs it and the orchestrator
/// reads it.
#[derive(Debug, Clone)]
pub struct SearchQuery {
    /// User- or system-supplied search text passed to each indexer.
    pub text: String,
    /// Categories to route on; an indexer runs only when its supported set
    /// intersects this set.
    pub categories: BTreeSet<IndexerCategory>,
    /// Soft cap on results forwarded to each indexer.
    pub limit: Option<u32>,
    /// The quality profile releases are scored against.
    pub profile: QualityProfile,
    /// Release groups the operator prefers, fed to the scorer.
    pub preferred_groups: Vec<String>,
    /// The library entity this search is for, or [`SearchTarget::free_text`] for
    /// a search that names no target.
    pub target: SearchTarget,
    /// The execution context the fan-out runs under, selecting each indexer's
    /// deadline ceiling (interactive request vs background acquisition loop).
    pub context: SearchContext,
    /// An upper bound on every routed indexer's deadline — what a caller's own
    /// budget has left — or `None` to leave each its `fanout_deadline`. An
    /// indexer cut at the bound is reported cut, never timed out, and is an
    /// [`IndexerFailure`], so the indexers that answered inside it still
    /// return their releases.
    pub budget: Option<Duration>,
}

/// The library entity a search is issued for.
///
/// Deliberately has no [`Default`]: a search that names no target is a real
/// decision with a real consequence — the promo/companion cliff falls back to
/// judging each release past its own title run, because nothing tells it that
/// *The Interview* is a film rather than an interview. Spelling that as
/// [`Self::free_text`] makes the choice visible at the call site instead of
/// something a caller can arrive at by forgetting a field.
#[derive(Debug, Clone)]
pub struct SearchTarget {
    titles: TargetTitles,
    before_home_release: bool,
    original_language: Option<LanguageCode>,
    tv: Option<TvSearch>,
}

impl SearchTarget {
    /// A search that names no library entity — the operator's free-text
    /// `/api/search`, and any path with nothing to exempt against.
    #[must_use]
    pub fn free_text() -> Self {
        Self {
            titles: TargetTitles::default(),
            before_home_release: false,
            original_language: None,
            tv: None,
        }
    }

    /// A search for the library entity `titles` names.
    ///
    /// Every title a matching release may legitimately carry belongs here, not
    /// just the top-level one: a TV search passes the series title **and** the
    /// wanted episode titles, because `Show.S01E03.The.Trailer.Park.1080p.WEB`
    /// is named after both and the cliff must not read the episode's own words
    /// as a companion-content tag. Entries that fold to nothing are dropped, so
    /// a caller can pass a nullable column straight through.
    #[must_use]
    pub fn for_library(titles: impl IntoIterator<Item = String>) -> Self {
        Self {
            titles: TargetTitles::new(titles),
            before_home_release: false,
            original_language: None,
            tv: None,
        }
    }

    /// The same target with the structured season/episode context a torznab
    /// `t=tvsearch` needs.
    #[must_use]
    pub fn with_tv(self, tv: TvSearch) -> Self {
        Self {
            tv: Some(tv),
            ..self
        }
    }

    /// The same target with the scorer's prerelease drop armed, for a movie
    /// with no home release out yet.
    #[must_use]
    pub fn with_before_home_release(self, before_home_release: bool) -> Self {
        Self {
            before_home_release,
            ..self
        }
    }

    /// The same target with the language the searched title was made in, so a
    /// release tagged with it passes the scorer's language cliff.
    /// `None` for a title whose original language is unknown.
    #[must_use]
    pub fn with_original_language(self, original_language: Option<LanguageCode>) -> Self {
        Self {
            original_language,
            ..self
        }
    }

    /// The library titles a matching release may legitimately be named after,
    /// folded to comparable token runs. Empty for a free-text search.
    #[must_use]
    pub const fn titles(&self) -> &TargetTitles {
        &self.titles
    }

    /// Whether the searched movie has no home release out yet. When `true`,
    /// prerelease releases are disqualified.
    #[must_use]
    pub const fn before_home_release(&self) -> bool {
        self.before_home_release
    }

    /// The language the searched title was made in, when known.
    #[must_use]
    pub const fn original_language(&self) -> Option<&LanguageCode> {
        self.original_language.as_ref()
    }

    /// The structured TV context, forwarded verbatim into each indexer's
    /// [`SearchRequest`]; the newznab/torznab adapter reads it to issue a
    /// `t=tvsearch`, while text-based trackers rely on the composed query text.
    #[must_use]
    pub const fn tv(&self) -> Option<&TvSearch> {
        self.tv.as_ref()
    }
}

/// A scored, de-duplicated release with its indexer attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedRelease {
    /// The merged raw release.
    pub release: Release,
    /// The parsed dimensions of `release.title`.
    pub parsed: ParsedRelease,
    /// The release's score against the query's profile.
    pub score: MatchScore,
    /// The tier it ranked on; `None` when its title names a format cider never
    /// imports.
    pub tier: Option<QualityTier>,
    /// The indexer whose copy was kept: `release.download_url` is its link.
    pub served_by: IndexerId,
    /// Every indexer that returned this release.
    pub indexers: BTreeSet<IndexerId>,
    /// Why the release was dropped when the drop may indicate a parser gap,
    /// or [`None`] for a kept release or a healthy policy rejection.
    pub unmatched_reason: Option<UnmatchedReason>,
}

/// One indexer's failure during a search, borrowed from its [`SearchOutcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexerFailure<'outcome> {
    /// The indexer that failed.
    pub indexer: IndexerId,
    /// Human-readable failure reason.
    pub reason: &'outcome str,
}

/// How a dialled indexer answered a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialOutcome {
    /// It answered, with releases or none, and said whether a cache answered.
    Answered { cache: Option<CacheStatus> },
    /// The caller's budget, or its wait for its turn at cider's own queue, ran
    /// out first: never the indexer's fault.
    Cut { reason: String },
    /// It did not answer before its own deadline, or its own request timed out.
    TimedOut { reason: String },
    /// It answered that it is rate limiting us, with the wait it named.
    RateLimited {
        reason: String,
        retry_after: Option<Duration>,
    },
    /// It answered with an error, or its search task failed: `Challenged`,
    /// `AuthRefused`, `Unreachable`, `Malformed` or `Failed`.
    Failed { reason: String, cause: SourceCause },
}

/// One routed indexer's answer to a search, and how long it took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialledIndexer {
    /// The indexer dialled.
    pub indexer: IndexerId,
    /// How it answered.
    pub outcome: DialOutcome,
    /// How long the search waited for it.
    pub elapsed: Duration,
}

impl DialOutcome {
    fn reason(&self) -> Option<&str> {
        match self {
            Self::Answered { .. } => None,
            Self::Cut { reason }
            | Self::TimedOut { reason }
            | Self::Failed { reason, .. }
            | Self::RateLimited { reason, .. } => Some(reason),
        }
    }
}

impl DialledIndexer {
    /// Its failure, or `None` when it answered.
    pub fn failure(&self) -> Option<IndexerFailure<'_>> {
        self.outcome.reason().map(|reason| IndexerFailure {
            indexer: self.indexer,
            reason,
        })
    }
}

/// The result of a search: ranked releases plus every routed indexer's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOutcome {
    /// Releases that succeeded, scored and sorted best → worst.
    pub ranked: Vec<RankedRelease>,
    /// Every routed indexer's answer, in the order they answered.
    pub dialled: Vec<DialledIndexer>,
}

impl SearchOutcome {
    /// How many routed indexers answered, with releases or without.
    #[must_use]
    pub fn answered(&self) -> usize {
        self.dialled
            .iter()
            .filter(|dialled| matches!(dialled.outcome, DialOutcome::Answered { .. }))
            .count()
    }

    /// The routed indexers that errored or timed out, in the order they
    /// answered. A failure does not abort the search.
    #[must_use]
    pub fn failures(&self) -> Vec<IndexerFailure<'_>> {
        self.dialled
            .iter()
            .filter_map(DialledIndexer::failure)
            .collect()
    }
}

/// Searches a fixed set of injected indexers in parallel.
pub struct SearchOrchestrator {
    indexers: Vec<Arc<dyn Indexer>>,
}

impl SearchOrchestrator {
    #[must_use]
    pub fn new(indexers: Vec<Arc<dyn Indexer>>) -> Self {
        Self { indexers }
    }

    /// Run `query` against every routed indexer in parallel, then parse,
    /// de-duplicate, score, and rank the merged results.
    ///
    /// Copies of a release merge only within one protocol: a torrent and an NZB
    /// of one title and size stay two results. Equal scores rank as every
    /// ranked list does, then by title.
    ///
    /// Category routing keeps only indexers whose `supported_categories()`
    /// intersect `query.categories`. Each routed indexer runs under its own
    /// `fanout_deadline` (derived from its configured timeout), capped at
    /// `query.budget`; a timeout or error becomes an [`IndexerFailure`] without
    /// aborting the search.
    pub async fn search(&self, query: SearchQuery) -> SearchOutcome {
        let request = SearchRequest {
            query: query.text.clone(),
            categories: query.categories.clone(),
            limit: query.limit,
            tv: query.target.tv().cloned(),
        };
        let mut runs = self.spawn_routed(&query.categories, &request, query.context, query.budget);
        let mut dialled = Vec::new();
        let mut merged: BTreeMap<DedupKey, MergedRelease> = BTreeMap::new();

        while let Some(joined) = runs.tasks.join_next().await {
            match joined {
                Ok(DialRun {
                    dialled: answer,
                    releases,
                }) => {
                    merge_releases(&mut merged, answer.indexer, releases);
                    dialled.push(answer);
                }
                Err(join_error) => dialled.push(runs.failure_of(&join_error)),
            }
        }

        SearchOutcome {
            ranked: rank(merged, &query),
            dialled,
        }
    }

    fn spawn_routed(
        &self,
        categories: &BTreeSet<IndexerCategory>,
        request: &SearchRequest,
        context: SearchContext,
        budget: Option<Duration>,
    ) -> RoutedRuns {
        let mut tasks = JoinSet::new();
        let mut indexers = HashMap::new();
        for indexer in self
            .indexers
            .iter()
            .filter(|indexer| routes(indexer.supported_categories(), categories))
        {
            let indexer = Arc::clone(indexer);
            let request = request.clone();
            let deadline =
                DialDeadline::of(fanout_deadline(indexer.request_timeout(), context), budget);
            let id = indexer.id();
            let task = tasks.spawn(async move { dial(indexer, request, deadline).await });
            indexers.insert(
                task.id(),
                RoutedIndexer {
                    indexer: id,
                    spawned: Instant::now(),
                },
            );
        }
        RoutedRuns { tasks, indexers }
    }
}

/// The deadline one dial runs under: the indexer's own, or the caller's budget
/// when that ends first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialDeadline {
    after: Duration,
    budget_first: bool,
}

impl DialDeadline {
    /// The indexer's `own` deadline, cut to `budget` when the budget ends first.
    pub fn of(own: Duration, budget: Option<Duration>) -> Self {
        match budget {
            Some(budget) if budget < own => Self {
                after: budget,
                budget_first: true,
            },
            Some(_) | None => Self {
                after: own,
                budget_first: false,
            },
        }
    }

    const fn elapsed(self) -> FailureKind {
        if self.budget_first {
            FailureKind::Cut
        } else {
            FailureKind::TimedOut
        }
    }
}

/// One dialled indexer's answer and the releases it answered with (none when
/// it failed).
pub struct DialRun {
    pub dialled: DialledIndexer,
    pub releases: Vec<Release>,
}

pub async fn dial(
    indexer: Arc<dyn Indexer>,
    request: SearchRequest,
    deadline: DialDeadline,
) -> DialRun {
    let id = indexer.id();
    let name = indexer.name().to_owned();
    let started = Instant::now();
    tracing::debug!(indexer = %name, "search: indexer fan-out start");
    // A per-indexer search error chains reqwest's full-URL transport message,
    // which for a private tracker carries the apikey in its query string; the
    // reason is surfaced to operators, so redact the credential-bearing URL —
    // the same scrub the `/test` probe path applies (`probe::unhealthy`).
    let result = tokio::time::timeout(deadline.after, indexer.search(request))
        .await
        .map_err(|elapsed: Elapsed| DialFailure {
            reason: elapsed.to_string(),
            kind: deadline.elapsed(),
        })
        .and_then(|search| search.map_err(|error| DialFailure::of(&error)));
    let elapsed = started.elapsed();
    log_dial(&name, elapsed, &result);
    let (outcome, releases) = match result {
        Ok(answer) => (
            DialOutcome::Answered {
                cache: answer.cache,
            },
            answer.releases,
        ),
        Err(failure) => (failure.into_outcome(), Vec::new()),
    };
    DialRun {
        dialled: DialledIndexer {
            indexer: id,
            outcome,
            elapsed,
        },
        releases,
    }
}

// Per-indexer diagnostics at production-visible levels: without them a
// hanging indexer is indistinguishable from a hanging scorer or storage
// write when a search stalls.
fn log_dial(name: &str, elapsed: Duration, result: &Result<SearchAnswer, DialFailure>) {
    match result {
        Ok(answer) => tracing::debug!(
            indexer = %name,
            ?elapsed,
            results = answer.releases.len(),
            "search: indexer answered"
        ),
        Err(failure) => tracing::warn!(
            indexer = %name,
            ?elapsed,
            reason = %redact::log_excerpt(&failure.reason),
            "search: indexer failed or timed out; continuing with the others"
        ),
    }
}

struct DialFailure {
    reason: String,
    kind: FailureKind,
}

/// How a failed dial or probe ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// cider's own limit ended it: never the indexer's fault.
    Cut,
    /// The indexer did not answer before its own deadline.
    TimedOut,
    /// The indexer is rate limiting us, with the wait it named.
    RateLimited { retry_after: Option<Duration> },
    /// The indexer failed in another way: `Challenged`, `AuthRefused`,
    /// `Unreachable`, `Malformed` or `Failed`.
    Failed(SourceCause),
}

impl FailureKind {
    pub const fn of(error: &IndexerError) -> Self {
        let kind = match error {
            IndexerError::RateLimited { retry_after } => Self::RateLimited {
                retry_after: *retry_after,
            },
            IndexerError::Unreachable {
                source: HttpError::Timeout,
            } => Self::TimedOut,
            IndexerError::TurnTimedOut => Self::Cut,
            IndexerError::Challenged { .. } => Self::Failed(SourceCause::Challenged),
            IndexerError::AuthFailed { .. } => Self::Failed(SourceCause::AuthRefused),
            IndexerError::Unreachable { .. } => Self::Failed(SourceCause::Unreachable),
            IndexerError::Parse { .. } => Self::Failed(SourceCause::Malformed),
            IndexerError::ForeignGrabLink | IndexerError::Other { .. } => {
                Self::Failed(SourceCause::Failed)
            }
        };
        debug_assert!(
            kind.invariant_held(),
            "invariant: a failed dial carries one of the five failure causes"
        );
        kind
    }

    // A rate limit and a timeout have variants of their own, and a blocked row is never dialled.
    const fn invariant_held(self) -> bool {
        match self {
            Self::Failed(cause) => matches!(
                cause,
                SourceCause::Challenged
                    | SourceCause::AuthRefused
                    | SourceCause::Unreachable
                    | SourceCause::Malformed
                    | SourceCause::Failed
            ),
            Self::Cut | Self::TimedOut | Self::RateLimited { .. } => true,
        }
    }
}

impl DialFailure {
    fn of(error: &IndexerError) -> Self {
        Self {
            reason: redact_url_for_display(&error.to_string()),
            kind: FailureKind::of(error),
        }
    }

    fn into_outcome(self) -> DialOutcome {
        let Self { reason, kind } = self;
        match kind {
            FailureKind::Cut => DialOutcome::Cut { reason },
            FailureKind::TimedOut => DialOutcome::TimedOut { reason },
            FailureKind::RateLimited { retry_after } => DialOutcome::RateLimited {
                reason,
                retry_after,
            },
            FailureKind::Failed(cause) => DialOutcome::Failed { reason, cause },
        }
    }
}

pub fn routes(
    supported: &BTreeSet<IndexerCategory>,
    requested: &BTreeSet<IndexerCategory>,
) -> bool {
    requested.iter().any(|requested| {
        supported
            .iter()
            .any(|supported| requested.matches(*supported))
    })
}

fn merge_releases(
    merged: &mut BTreeMap<DedupKey, MergedRelease>,
    indexer: IndexerId,
    releases: Vec<Release>,
) {
    for release in releases {
        let key = DedupKey {
            title: release.title.clone(),
            size_bytes: release.size_bytes,
            tie_order: release.protocol.tie_order(),
        };
        merged
            .entry(key)
            .and_modify(|existing| existing.absorb(indexer, &release))
            .or_insert_with(|| MergedRelease::seed(indexer, release));
    }
}

fn rank(merged: BTreeMap<DedupKey, MergedRelease>, query: &SearchQuery) -> Vec<RankedRelease> {
    let now = Timestamp::now();
    let mut ranked: Vec<RankedRelease> = merged
        .into_values()
        .map(|entry| entry.into_ranked(query, now))
        .collect();
    ranked.sort_by_key(ReleaseOrder::of_ranked);
    ranked
}

struct RoutedRuns {
    tasks: JoinSet<DialRun>,
    indexers: HashMap<TaskId, RoutedIndexer>,
}

struct RoutedIndexer {
    indexer: IndexerId,
    spawned: Instant,
}

impl RoutedRuns {
    // A task that panicked reports no elapsed time of its own, so it is measured
    // from its spawn.
    fn failure_of(&self, join_error: &JoinError) -> DialledIndexer {
        let Some(RoutedIndexer { indexer, spawned }) = self.indexers.get(&join_error.id()) else {
            unreachable!("invariant: every spawned search task's indexer is recorded");
        };
        DialledIndexer {
            indexer: *indexer,
            outcome: DialOutcome::Failed {
                reason: redact_url_for_display(&join_error.to_string()),
                cause: SourceCause::Failed,
            },
            elapsed: spawned.elapsed(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DedupKey {
    title: String,
    size_bytes: u64,
    // Stands in for the release's protocol: one-to-one with it, and ordered.
    tie_order: u8,
}

struct MergedRelease {
    release: Release,
    served_by: IndexerId,
    indexers: BTreeSet<IndexerId>,
}

impl MergedRelease {
    fn seed(indexer: IndexerId, release: Release) -> Self {
        let indexers = BTreeSet::from([indexer]);
        Self {
            release,
            served_by: indexer,
            indexers,
        }
    }

    // Seeders ratchet to the max across indexers; the remaining fields
    // (download_url, published_at, leechers) are kept from whichever indexer
    // seeded the entry first, which `served_by` names, so a grab goes through
    // the indexer whose link it fetches. Completion order is not deterministic,
    // so for a release reported by several trackers that copy is arbitrary
    // among them. The IMDb id is taken from any copy that carries one, so a copy an indexer
    // tagged decides the movie predicate whatever the arrival order; between
    // two different ids the first stays, a named residual.
    fn absorb(&mut self, indexer: IndexerId, incoming: &Release) {
        self.indexers.insert(indexer);
        self.release.seeders = self.release.seeders.max(incoming.seeders);
        if self.release.imdb_id.is_none() {
            self.release.imdb_id.clone_from(&incoming.imdb_id);
        }
    }

    fn into_ranked(self, query: &SearchQuery, now: Timestamp) -> RankedRelease {
        let parsed = cider_parser::parse(&self.release.title);
        // Derived once per release, and only when the search names no target: it
        // re-parses every word of the title to find the tag onset, which is
        // wasted work whenever an exemption set exists.
        let title_run = if query.target.titles().is_empty() {
            cider_parser::title_of(&self.release.title, &parsed)
        } else {
            String::new()
        };
        let signals = ReleaseSignals {
            title: &self.release.title,
            protocol: self.release.protocol,
            seeders: self.release.seeders,
            published_at: self.release.published_at,
            now,
            preferred_groups: &query.preferred_groups,
            before_home_release: query.target.before_home_release(),
            marker_scope: MarkerScope::for_search(query.target.titles(), &title_run),
            tier_source: TierSource::Title {
                category_codec: category_codec(&self.release.categories),
            },
            original_language: query.target.original_language(),
        };
        let score = score(&parsed, &query.profile, &signals);
        let unmatched_reason = unmatched_reason(&parsed, &score, signals.tier_source);
        RankedRelease {
            tier: release_tier(&parsed, signals.tier_source),
            release: self.release,
            parsed,
            score,
            served_by: self.served_by,
            indexers: self.indexers,
            unmatched_reason,
        }
    }
}

// A release with no music category yields `None`, so a video release is never nudged onto an audio tier.
fn category_codec(categories: &BTreeSet<IndexerCategory>) -> Option<AudioCodec> {
    categories.iter().find_map(|category| match category {
        IndexerCategory::MusicLossless => Some(AudioCodec::Flac),
        IndexerCategory::MusicMP3 => Some(AudioCodec::Mp3),
        _ => None,
    })
}

#[cfg(test)]
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        reason = "tests may panic to signal failure"
    )]
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use jiff::{SignedDuration, Timestamp};
    use url::Url;

    use super::SearchTarget;
    use cider_core::TargetTitles;

    use cider_core::{
        ImdbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseProtocol,
    };
    use cider_http::cache::CacheStatus;
    use cider_http::error::HttpError;
    use cider_indexers::{
        Indexer, IndexerCategory, IndexerError, IndexerId, ParseErrorKind, Release, SearchAnswer,
        SearchRequest,
    };
    use cider_storage::SourceCause;

    use super::{DialOutcome, SearchContext, SearchOrchestrator, SearchQuery, fanout_deadline};

    struct StubIndexer {
        id: IndexerId,
        name: String,
        categories: BTreeSet<IndexerCategory>,
        outcome: StubOutcome,
        timeout: Option<Duration>,
    }

    const STUB_RETRY_AFTER: Duration = Duration::from_secs(30);

    enum StubOutcome {
        Releases(Vec<Release>),
        Cached(CacheStatus),
        Error,
        ErrorWithUrl(String),
        Failing(fn() -> IndexerError),
        RateLimited,
        RequestTimeout,
        Delay(Duration, Vec<Release>),
        Panic,
    }

    impl StubIndexer {
        fn healthy(id: i64, releases: Vec<Release>) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Releases(releases),
                timeout: None,
            })
        }

        fn erroring_with_url(id: i64, url: &str) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::ErrorWithUrl(url.to_owned()),
                timeout: None,
            })
        }

        fn erroring(id: i64) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Error,
                timeout: None,
            })
        }

        fn rate_limited(id: i64) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::RateLimited,
                timeout: None,
            })
        }

        fn request_timing_out(id: i64) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::RequestTimeout,
                timeout: None,
            })
        }

        fn panicking(id: i64) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Panic,
                timeout: None,
            })
        }

        fn failing(id: i64, error: fn() -> IndexerError) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Failing(error),
                timeout: None,
            })
        }

        fn cached(id: i64, cache: CacheStatus) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Cached(cache),
                timeout: None,
            })
        }

        fn slow(id: i64, delay: Duration, releases: Vec<Release>) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Delay(delay, releases),
                timeout: None,
            })
        }

        fn music(id: i64) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MusicLossless]),
                outcome: StubOutcome::Releases(Vec::new()),
                timeout: None,
            })
        }

        fn slow_with_timeout(
            id: i64,
            delay: Duration,
            timeout: Duration,
            releases: Vec<Release>,
        ) -> Arc<dyn Indexer> {
            Arc::new(Self {
                id: IndexerId::new(id),
                name: format!("stub {id}"),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                outcome: StubOutcome::Delay(delay, releases),
                timeout: Some(timeout),
            })
        }
    }

    #[async_trait]
    impl Indexer for StubIndexer {
        fn id(&self) -> IndexerId {
            self.id
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn supported_categories(&self) -> &BTreeSet<IndexerCategory> {
            &self.categories
        }

        fn request_timeout(&self) -> Option<Duration> {
            self.timeout
        }

        async fn search(&self, _request: SearchRequest) -> Result<SearchAnswer, IndexerError> {
            let answer = |releases: &[Release]| SearchAnswer {
                releases: releases.to_vec(),
                cache: None,
            };
            match &self.outcome {
                StubOutcome::Releases(releases) => Ok(answer(releases)),
                StubOutcome::Cached(cache) => Ok(SearchAnswer {
                    releases: Vec::new(),
                    cache: Some(*cache),
                }),
                StubOutcome::Error => Err(IndexerError::Parse {
                    detail: "tracker layout changed".to_owned(),
                    kind: ParseErrorKind::MissingField,
                }),
                StubOutcome::ErrorWithUrl(url) => Err(IndexerError::Other {
                    source: format!("error sending request for url ({url})").into(),
                }),
                StubOutcome::Failing(error) => Err(error()),
                StubOutcome::RateLimited => Err(IndexerError::RateLimited {
                    retry_after: Some(STUB_RETRY_AFTER),
                }),
                StubOutcome::RequestTimeout => Err(IndexerError::Unreachable {
                    source: HttpError::Timeout,
                }),
                StubOutcome::Delay(delay, releases) => {
                    tokio::time::sleep(*delay).await;
                    Ok(answer(releases))
                }
                StubOutcome::Panic => panic!("the tracker adapter crashed"),
            }
        }

        async fn health(&self) -> Result<(), IndexerError> {
            Ok(())
        }
    }

    fn url() -> Url {
        Url::parse("magnet:?xt=urn:btih:abc").expect("static magnet URL parses")
    }

    fn release(title: &str, size_bytes: u64, seeders: Option<u32>) -> Release {
        Release {
            title: title.to_owned(),
            download_url: url(),
            protocol: ReleaseProtocol::Torrent,
            size_bytes,
            seeders,
            leechers: None,
            published_at: Timestamp::now(),
            categories: BTreeSet::from([IndexerCategory::MoviesHD]),
            source_signals: None,
            audio: None,
            imdb_id: None,
        }
    }

    #[test]
    fn for_library_drops_titles_that_fold_to_nothing() {
        // Callers pass nullable columns straight through — a titleless episode
        // row must contribute nothing rather than an empty exemption entry.
        assert!(
            SearchTarget::for_library([String::new(), "   ".to_owned()])
                .titles()
                .is_empty()
        );
        assert_eq!(
            &TargetTitles::new(["Breaking Bad"]),
            SearchTarget::for_library(["  ".to_owned(), "Breaking Bad".to_owned()]).titles(),
        );
    }

    #[test]
    fn the_before_home_release_flag_reaches_the_scorer_through_the_target() {
        // The prerelease drop is armed per movie and read by the scorer off
        // the target, so the two ends of that thread are pinned together.
        let mut query = movies_query();
        let cam = release("Some.Movie.2026.CAM.x264", 1, Some(50));
        let ranked = |query: &SearchQuery| {
            super::MergedRelease::seed(IndexerId::new(1), cam.clone())
                .into_ranked(query, Timestamp::now())
        };

        // Read the prerelease component alone: the cam tier is outside the test
        // profile either way, so `is_disqualified` cannot tell the two apart.
        let prerelease = |query: &SearchQuery| {
            ranked(query)
                .score
                .components
                .get("prerelease")
                .copied()
                .unwrap_or_default()
        };

        query.target = SearchTarget::for_library(["Some Movie".to_owned()]);
        assert_eq!(0, prerelease(&query), "disarmed, the cam drop stays silent");

        query.target =
            SearchTarget::for_library(["Some Movie".to_owned()]).with_before_home_release(true);
        assert!(
            prerelease(&query) < 0,
            "arming it on the target fires the cam drop"
        );
    }

    fn movies_query() -> SearchQuery {
        SearchQuery {
            text: "the matrix".to_owned(),
            categories: BTreeSet::from([IndexerCategory::MoviesHD]),
            limit: None,
            profile: QualityProfile {
                name: "HD English".to_owned(),
                media_type: MediaType::Movies,
                allowed: BTreeSet::from([QualityTier::WebDl1080p, QualityTier::WebDl720p]),
                preferred_order: vec![QualityTier::WebDl1080p, QualityTier::WebDl720p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            preferred_groups: Vec::new(),
            target: SearchTarget::free_text(),
            context: SearchContext::ApiRequest,
            budget: None,
        }
    }

    fn movies_query_ctx(context: SearchContext) -> SearchQuery {
        SearchQuery {
            context,
            ..movies_query()
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn fan_out_aggregates_healthy_and_records_failures() {
        let healthy = StubIndexer::healthy(
            1,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let erroring = StubIndexer::erroring(2);
        let slow = StubIndexer::slow(3, Duration::from_mins(2), Vec::new());
        let orchestrator = SearchOrchestrator::new(vec![healthy, erroring, slow]);

        let outcome = orchestrator.search(movies_query()).await;

        assert_eq!(1, outcome.ranked.len());
        assert_eq!(
            "The.Matrix.1999.1080p.WEB-DL-FLUX",
            outcome.ranked[0].release.title,
        );
        assert_eq!(2, outcome.failures().len());
        let failed_ids: BTreeSet<i64> = outcome
            .failures()
            .iter()
            .map(|failure| failure.indexer.row())
            .collect();
        assert!(failed_ids.contains(&2));
        assert!(failed_ids.contains(&3));
        assert_eq!(1, outcome.answered(), "only the healthy indexer answered");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn every_routed_indexer_reports_how_it_answered_and_how_long_it_took() {
        let healthy = StubIndexer::slow(3, Duration::from_secs(2), Vec::new());
        let limited = StubIndexer::rate_limited(4);
        let erroring = StubIndexer::erroring(1);
        let panicking = StubIndexer::panicking(2);
        let slow = StubIndexer::slow(5, Duration::from_mins(2), Vec::new());
        let orchestrator =
            SearchOrchestrator::new(vec![healthy, limited, erroring, panicking, slow]);

        let outcome = orchestrator.search(movies_query()).await;
        let mut dialled: Vec<(i64, &str, Duration)> = outcome
            .dialled
            .iter()
            .map(|dialled| {
                (
                    dialled.indexer.row(),
                    kind(&dialled.outcome),
                    dialled.elapsed,
                )
            })
            .collect();
        dialled.sort_unstable();

        assert_eq!(
            vec![
                (1, "failed", Duration::ZERO),
                (2, "failed", Duration::ZERO),
                (3, "answered", Duration::from_secs(2)),
                (4, "rate limited", Duration::ZERO),
                (
                    5,
                    "timed out",
                    fanout_deadline(None, SearchContext::ApiRequest),
                ),
            ],
            dialled,
            "each routed indexer is reported once, with how it answered and the time the \
             search waited for it",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_indexer_whose_own_request_timed_out_is_reported_timed_out() {
        let timing_out = StubIndexer::request_timing_out(2);
        let erroring = StubIndexer::erroring(1);
        let orchestrator = SearchOrchestrator::new(vec![timing_out, erroring]);

        let outcome = orchestrator.search(movies_query()).await;
        let mut dialled: Vec<(i64, &str)> = outcome
            .dialled
            .iter()
            .map(|dialled| (dialled.indexer.row(), kind(&dialled.outcome)))
            .collect();
        dialled.sort_unstable();

        assert_eq!(
            vec![(1, "failed"), (2, "timed out")],
            dialled,
            "an indexer whose own HTTP request timed out is a timeout like one cut at the \
             fan-out deadline, and any other error stays a failure",
        );
    }

    fn kind(outcome: &DialOutcome) -> &'static str {
        match outcome {
            DialOutcome::Answered { .. } => "answered",
            DialOutcome::Cut { .. } => "cut",
            DialOutcome::TimedOut { .. } => "timed out",
            DialOutcome::RateLimited { .. } => "rate limited",
            DialOutcome::Failed { .. } => "failed",
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn each_indexer_error_is_reported_with_its_cause() {
        let orchestrator = SearchOrchestrator::new(vec![
            StubIndexer::failing(1, || IndexerError::AuthFailed {
                reason: "bad key".to_owned(),
            }),
            StubIndexer::failing(9, || IndexerError::Unreachable {
                source: HttpError::Connect("connection refused".to_owned()),
            }),
            StubIndexer::erroring(5),
            StubIndexer::failing(3, || IndexerError::ForeignGrabLink),
            StubIndexer::failing(6, || IndexerError::Other {
                source: "slskd is not logged in".into(),
            }),
            StubIndexer::failing(8, || IndexerError::TurnTimedOut),
            StubIndexer::request_timing_out(7),
            StubIndexer::rate_limited(4),
            StubIndexer::panicking(2),
        ]);

        let outcome = orchestrator.search(movies_query()).await;
        let mut dialled: Vec<(i64, &str, Option<SourceCause>)> = outcome
            .dialled
            .iter()
            .map(|dialled| {
                let cause = match &dialled.outcome {
                    DialOutcome::Failed { cause, .. } => Some(*cause),
                    DialOutcome::Answered { .. }
                    | DialOutcome::Cut { .. }
                    | DialOutcome::TimedOut { .. }
                    | DialOutcome::RateLimited { .. } => None,
                };
                (dialled.indexer.row(), kind(&dialled.outcome), cause)
            })
            .collect();
        dialled.sort_unstable_by_key(|(indexer, _kind, _cause)| *indexer);

        assert_eq!(
            vec![
                (1, "failed", Some(SourceCause::AuthRefused)),
                (2, "failed", Some(SourceCause::Failed)),
                (3, "failed", Some(SourceCause::Failed)),
                (4, "rate limited", None),
                (5, "failed", Some(SourceCause::Malformed)),
                (6, "failed", Some(SourceCause::Failed)),
                (7, "timed out", None),
                (8, "cut", None),
                (9, "failed", Some(SourceCause::Unreachable)),
            ],
            dialled,
            "a refused login, an unreachable host and an unreadable answer keep their cause; a \
             wait for the indexer's turn at cider's own queue is a cut, never the source's \
             timeout",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_dial_the_budget_ends_is_cut_and_one_its_own_deadline_ends_timed_out() {
        const BUDGET: Duration = Duration::from_secs(20);
        let own_deadline_first = StubIndexer::slow(2, Duration::from_mins(2), Vec::new());
        let budget_first = StubIndexer::slow_with_timeout(
            1,
            Duration::from_mins(2),
            Duration::from_secs(25),
            Vec::new(),
        );
        let orchestrator = SearchOrchestrator::new(vec![own_deadline_first, budget_first]);

        let outcome = orchestrator
            .search(SearchQuery {
                budget: Some(BUDGET),
                ..movies_query()
            })
            .await;
        let mut dialled: Vec<(i64, &str, Duration)> = outcome
            .dialled
            .iter()
            .map(|dialled| {
                (
                    dialled.indexer.row(),
                    kind(&dialled.outcome),
                    dialled.elapsed,
                )
            })
            .collect();
        dialled.sort_unstable();

        assert_eq!(
            vec![
                (1, "cut", BUDGET),
                (
                    2,
                    "timed out",
                    fanout_deadline(None, SearchContext::ApiRequest)
                ),
            ],
            dialled,
            "an indexer whose own deadline is under the caller's budget times out at it, and \
             one the budget stops first is cut",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_answer_carries_the_cache_status_its_indexer_read() {
        let orchestrator = SearchOrchestrator::new(vec![
            StubIndexer::cached(1, CacheStatus::Hit),
            StubIndexer::healthy(2, Vec::new()),
        ]);

        let outcome = orchestrator.search(movies_query()).await;
        let mut answers: Vec<(i64, DialOutcome)> = outcome
            .dialled
            .iter()
            .map(|dialled| (dialled.indexer.row(), dialled.outcome.clone()))
            .collect();
        answers.sort_unstable_by_key(|(indexer, _outcome)| *indexer);

        assert_eq!(
            vec![
                (
                    1,
                    DialOutcome::Answered {
                        cache: Some(CacheStatus::Hit)
                    }
                ),
                (2, DialOutcome::Answered { cache: None }),
            ],
            answers,
            "an answer carries the cache status its indexer read, and none when it read none",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_indexer_answering_with_nothing_counts_as_answered() {
        let empty = StubIndexer::healthy(1, Vec::new());
        let erroring = StubIndexer::erroring(2);
        let orchestrator = SearchOrchestrator::new(vec![empty, erroring]);

        let outcome = orchestrator.search(movies_query()).await;

        assert_eq!(
            (0, 1, 1),
            (
                outcome.ranked.len(),
                outcome.failures().len(),
                outcome.answered()
            ),
            "the empty answer is an answer and the error a failure",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_panicking_indexer_is_named_in_its_failure() {
        let healthy = StubIndexer::healthy(
            1,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let crashing = StubIndexer::panicking(2);
        let orchestrator = SearchOrchestrator::new(vec![healthy, crashing]);

        let outcome = orchestrator.search(movies_query()).await;

        // The reason quotes the panic beside the task id the runtime assigned,
        // so only its indexer and that it reports a panic are compared.
        assert_eq!(
            (vec![2], vec![true], 1),
            (
                outcome
                    .failures()
                    .iter()
                    .map(|failure| failure.indexer.row())
                    .collect::<Vec<_>>(),
                outcome
                    .failures()
                    .iter()
                    .map(|failure| failure.reason.contains("panicked"))
                    .collect::<Vec<_>>(),
                outcome.ranked.len(),
            ),
            "the panicked task's failure names its indexer, and the healthy one's release stays",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn only_a_rate_limit_answer_is_rate_limited_with_its_wait() {
        let limited = StubIndexer::rate_limited(1);
        let erroring = StubIndexer::erroring(2);
        let slow = StubIndexer::slow(3, Duration::from_mins(2), Vec::new());
        let orchestrator = SearchOrchestrator::new(vec![limited, erroring, slow]);

        let outcome = orchestrator.search(movies_query()).await;

        let waits: BTreeSet<(i64, Option<Duration>)> = outcome
            .dialled
            .iter()
            .filter_map(|dialled| match &dialled.outcome {
                DialOutcome::RateLimited { retry_after, .. } => {
                    Some((dialled.indexer.row(), *retry_after))
                }
                DialOutcome::Answered { .. }
                | DialOutcome::Cut { .. }
                | DialOutcome::TimedOut { .. }
                | DialOutcome::Failed { .. } => None,
            })
            .collect();
        assert_eq!(BTreeSet::from([(1, Some(STUB_RETRY_AFTER))]), waits,);
        assert_eq!(
            3,
            outcome.failures().len(),
            "a rate limit is still a failure"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_raised_indexer_timeout_grants_a_longer_fan_out_deadline() {
        // A slow-but-alive indexer (apibay's ~24s good path) whose configured
        // timeout raises its fan-out deadline answers within it, where the
        // default 15s floor would have recorded it as a timeout failure.
        let slow = StubIndexer::slow_with_timeout(
            1,
            Duration::from_secs(24),
            Duration::from_secs(25),
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let orchestrator = SearchOrchestrator::new(vec![slow]);

        let outcome = orchestrator.search(movies_query()).await;

        assert!(
            outcome.failures().is_empty(),
            "a 24s answer must fit the raised deadline: {:?}",
            outcome.failures(),
        );
        assert_eq!(1, outcome.ranked.len());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_budget_cuts_a_hanging_indexer_and_keeps_the_answering_ones() {
        // A caller spending what is left of its own budget (search-missing's
        // later sub-scopes) caps every indexer at it: the hanging one fails at
        // the budget, and the one that answered inside it keeps its release.
        const BUDGET: Duration = Duration::from_secs(2);
        let answering = StubIndexer::slow(
            1,
            Duration::from_secs(1),
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let hanging = StubIndexer::slow(2, Duration::from_mins(2), Vec::new());
        let orchestrator = SearchOrchestrator::new(vec![answering, hanging]);
        let started = tokio::time::Instant::now();

        let outcome = orchestrator
            .search(SearchQuery {
                budget: Some(BUDGET),
                ..movies_query()
            })
            .await;

        assert_eq!(BUDGET, started.elapsed(), "the search ends at the budget");
        assert_eq!(
            vec!["The.Matrix.1999.1080p.WEB-DL-FLUX"],
            outcome
                .ranked
                .iter()
                .map(|ranked| ranked.release.title.as_str())
                .collect::<Vec<_>>(),
            "the answering indexer's release is kept",
        );
        assert_eq!(
            vec![2],
            outcome
                .failures()
                .iter()
                .map(|failure| failure.indexer.row())
                .collect::<Vec<_>>(),
            "the hanging indexer fails at the budget",
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_slow_indexer_without_a_raised_timeout_still_times_out_at_the_floor() {
        // The same 24s delay under the default floor (no configured timeout)
        // is recorded as a failure — proving the deadline is genuinely derived
        // from the per-indexer timeout, not universally widened.
        let slow = StubIndexer::slow(
            1,
            Duration::from_secs(24),
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let orchestrator = SearchOrchestrator::new(vec![slow]);

        let outcome = orchestrator.search(movies_query()).await;

        assert!(outcome.ranked.is_empty());
        assert_eq!(1, outcome.failures().len());
        assert_eq!(1, outcome.failures()[0].indexer.row());
    }

    #[test]
    fn fanout_deadline_ceiling_stays_below_the_router_request_timeout() {
        // No compile-time link exists to cider-api's `REQUEST_TIMEOUT_SECS`
        // (30s). This pin keeps the fan-out's worst case comfortably inside
        // the router layer so a hanging indexer degrades to a per-indexer
        // failure with partial results, never a whole-request 503.
        assert!(super::FANOUT_DEADLINE_MAX < Duration::from_secs(30));
        assert_eq!(Duration::from_secs(15), super::FANOUT_DEADLINE_MIN);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn background_context_lets_a_slow_indexer_answer_past_the_api_ceiling() {
        // A 60s-timeout indexer answering at 40s is cut by the 28s API clamp but
        // must complete under a background acquisition loop where no router
        // timeout applies — the Soulseek acquisition case.
        let slow = StubIndexer::slow_with_timeout(
            1,
            Duration::from_secs(40),
            Duration::from_mins(1),
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let orchestrator = SearchOrchestrator::new(vec![slow]);

        let outcome = orchestrator
            .search(movies_query_ctx(SearchContext::Background))
            .await;

        assert!(
            outcome.failures().is_empty(),
            "a 40s answer must fit the background deadline: {:?}",
            outcome.failures(),
        );
        assert_eq!(1, outcome.ranked.len());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn api_context_still_cuts_the_same_slow_indexer_at_the_ceiling() {
        // The reciprocal guard: under the interactive clamp the identical
        // 40s answer is cut at the 28s ceiling and recorded as a per-indexer
        // failure, never allowed to ride the 30s router layer.
        let slow = StubIndexer::slow_with_timeout(
            1,
            Duration::from_secs(40),
            Duration::from_mins(1),
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let orchestrator = SearchOrchestrator::new(vec![slow]);

        let outcome = orchestrator
            .search(movies_query_ctx(SearchContext::ApiRequest))
            .await;

        assert!(outcome.ranked.is_empty());
        assert_eq!(1, outcome.failures().len());
    }

    #[test]
    fn fanout_deadline_derives_from_the_indexer_timeout() {
        use super::{SearchContext, fanout_deadline};
        // No configured timeout runs under the floor (historical fixed budget).
        assert_eq!(
            Duration::from_secs(15),
            fanout_deadline(None, SearchContext::ApiRequest),
        );
        // A short timeout still gets at least the floor.
        assert_eq!(
            Duration::from_secs(15),
            fanout_deadline(Some(Duration::from_secs(5)), SearchContext::ApiRequest),
        );
        // A long timeout gets its own value plus the margin.
        assert_eq!(
            Duration::from_secs(25 + 3),
            fanout_deadline(Some(Duration::from_secs(25)), SearchContext::ApiRequest),
        );
        // Anything at/over the ceiling is clamped so the fan-out stays under the
        // router layer even if a bad stored value slipped past the API cap.
        assert_eq!(
            super::FANOUT_DEADLINE_MAX,
            fanout_deadline(Some(Duration::from_mins(2)), SearchContext::ApiRequest),
        );
    }

    #[test]
    fn fanout_deadline_background_honors_the_full_request_timeout() {
        use super::{SearchContext, fanout_deadline};
        // A 60s-timeout indexer (Soulseek's request timeout, past the 28s clamp,
        // is the real case) gets timeout + margin with NO 28s API clamp in a
        // background loop, so its search can settle instead of being cut short.
        assert_eq!(
            Duration::from_secs(60 + 3),
            fanout_deadline(Some(Duration::from_mins(1)), SearchContext::Background),
        );
        // Still floored for a tiny timeout.
        assert_eq!(
            Duration::from_secs(15),
            fanout_deadline(Some(Duration::from_secs(1)), SearchContext::Background),
        );
        // A pathological stored value is still bounded by the generous background
        // ceiling so a background leg can never hang unboundedly.
        assert_eq!(
            super::FANOUT_DEADLINE_BACKGROUND_MAX,
            fanout_deadline(Some(Duration::from_mins(10)), SearchContext::Background),
        );
        // The two contexts are genuinely different budgets.
        assert!(super::FANOUT_DEADLINE_BACKGROUND_MAX > super::FANOUT_DEADLINE_MAX);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recorded_failure_reason_redacts_the_apikey_bearing_url() {
        const SECRET: &str = "supersecretapikey";
        let erroring = StubIndexer::erroring_with_url(
            1,
            &format!("https://tracker.example/api?t=search&apikey={SECRET}"),
        );
        let orchestrator = SearchOrchestrator::new(vec![erroring]);

        let outcome = orchestrator.search(movies_query()).await;

        assert_eq!(1, outcome.failures().len());
        assert!(
            !outcome.failures()[0].reason.contains(SECRET),
            "the apikey must not appear in the recorded failure reason: {}",
            outcome.failures()[0].reason,
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parent_category_request_routes_to_child_only_indexer() {
        // Regression: the SPA sends the Newznab parent code (Movies -> 2000)
        // while Prowlarr indexers advertise child codes (2040 ...). Exact-set
        // routing matched nothing and returned [] without querying any indexer.
        let healthy = StubIndexer::healthy(
            1,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(20))],
        );
        let orchestrator = SearchOrchestrator::new(vec![healthy]);

        let mut query = movies_query();
        query.categories = BTreeSet::from([IndexerCategory::Other(2000)]);

        let outcome = orchestrator.search(query).await;

        assert_eq!(
            1,
            outcome.ranked.len(),
            "parent code 2000 must route to the 2040 indexer",
        );
        assert!(outcome.failures().is_empty());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_merged_release_names_the_indexer_whose_link_it_kept() {
        const TITLE: &str = "The.Matrix.1999.1080p.WEB-DL-FLUX";
        let copy = |link: &str| Release {
            download_url: Url::parse(link).expect("a magnet"),
            ..release(TITLE, 100, Some(10))
        };
        // `alpha` sorts first but answers last, so `beta`'s copy is kept.
        let alpha = StubIndexer::slow(
            1,
            Duration::from_secs(1),
            vec![copy("magnet:?xt=urn:btih:alpha")],
        );
        let beta = StubIndexer::healthy(2, vec![copy("magnet:?xt=urn:btih:beta")]);

        let outcome = SearchOrchestrator::new(vec![alpha, beta])
            .search(movies_query())
            .await;

        let kept: Vec<(i64, &str)> = outcome
            .ranked
            .iter()
            .map(|ranked| (ranked.served_by.row(), ranked.release.download_url.as_str()))
            .collect();
        assert_eq!(vec![(2, "magnet:?xt=urn:btih:beta")], kept);
    }

    fn merged_imdb(copies: Vec<Release>) -> Option<ImdbId> {
        let mut merged = BTreeMap::new();
        for (row, copy) in (1..).zip(copies) {
            super::merge_releases(&mut merged, IndexerId::new(row), vec![copy]);
        }
        assert_eq!(1, merged.len(), "the copies merge into one release");
        merged
            .into_values()
            .next()
            .and_then(|entry| entry.release.imdb_id)
    }

    fn with_imdb(release: &Release, imdb: &str) -> Release {
        Release {
            imdb_id: Some(ImdbId::try_from(imdb).expect("valid imdb id")),
            ..release.clone()
        }
    }

    #[test]
    fn a_merged_release_keeps_the_imdb_id_any_copy_carries_in_either_order() {
        let untagged = release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(10));
        let tagged = with_imdb(&untagged, "tt0133093");
        for copies in [
            vec![untagged.clone(), tagged.clone()],
            vec![tagged.clone(), untagged],
        ] {
            assert_eq!(
                tagged.imdb_id,
                merged_imdb(copies),
                "the tagged copy's id survives the merge whichever copy arrives first",
            );
        }
    }

    #[test]
    fn a_merged_release_keeps_the_first_of_two_different_imdb_ids() {
        let untagged = release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(10));
        let first = with_imdb(&untagged, "tt0133093");
        let second = with_imdb(&untagged, "tt0234215");
        assert_eq!(
            first.imdb_id,
            merged_imdb(vec![first.clone(), second]),
            "a later copy's different id never replaces the first",
        );
    }

    #[test]
    fn a_merged_release_keeps_the_most_seeders_in_either_order() {
        let merged_seeders = |first: Option<u32>, second: Option<u32>| {
            let mut merged = BTreeMap::new();
            for (row, seeders) in (1..).zip([first, second]) {
                super::merge_releases(
                    &mut merged,
                    IndexerId::new(row),
                    vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, seeders)],
                );
            }
            merged
                .into_values()
                .next()
                .and_then(|entry| entry.release.seeders)
        };
        assert_eq!(
            vec![Some(7), Some(7), Some(5), Some(4), Some(4), None],
            [
                (Some(3), Some(7)),
                (Some(7), Some(3)),
                (Some(5), Some(5)),
                (Some(4), None),
                (None, Some(4)),
                (None, None),
            ]
            .into_iter()
            .map(|(first, second)| merged_seeders(first, second))
            .collect::<Vec<_>>(),
            "a merged release keeps the larger count, a known one over none",
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn different_size_is_not_deduped() {
        let a = StubIndexer::healthy(
            1,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(10))],
        );
        let b = StubIndexer::healthy(
            2,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 200, Some(10))],
        );
        let orchestrator = SearchOrchestrator::new(vec![a, b]);

        let outcome = orchestrator.search(movies_query()).await;

        assert_eq!(2, outcome.ranked.len());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn category_routing_skips_non_matching_indexers() {
        let movies = StubIndexer::healthy(
            1,
            vec![release("The.Matrix.1999.1080p.WEB-DL-FLUX", 100, Some(10))],
        );
        let music = StubIndexer::music(2);
        let orchestrator = SearchOrchestrator::new(vec![movies, music]);

        let outcome = orchestrator.search(movies_query()).await;

        assert!(outcome.failures().is_empty());
        assert_eq!(1, outcome.ranked.len());
    }

    fn music_release(title: &str, seeders: Option<u32>) -> Release {
        Release {
            title: title.to_owned(),
            download_url: url(),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 500_000_000,
            seeders,
            leechers: None,
            published_at: Timestamp::now(),
            categories: BTreeSet::from([IndexerCategory::MusicLossless]),
            source_signals: None,
            audio: None,
            imdb_id: None,
        }
    }

    fn music_query() -> SearchQuery {
        SearchQuery {
            text: "nine inch nails ghosts i-iv".to_owned(),
            categories: BTreeSet::from([IndexerCategory::MusicLossless]),
            limit: None,
            profile: QualityProfile {
                name: "Music HQ".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac, QualityTier::Mp3_320]),
                preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320],
                upgrade_allowed: true,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            preferred_groups: Vec::new(),
            target: SearchTarget::free_text(),
            context: SearchContext::ApiRequest,
            budget: None,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn codeless_music_release_is_not_disqualified_via_indexer_category() {
        // End-to-end of the under-return fix: a lossless-category release whose
        // title names no codec (the shape of most of apibay's cat-104 hits, the
        // 14-seeder one included) must rank as a kept, non-disqualified result —
        // the orchestrator threads the indexer's MusicLossless category into the
        // scorer so it classifies on FLAC instead of the disqualification cliff.
        let mut categories = BTreeSet::new();
        categories.insert(IndexerCategory::MusicLossless);
        let indexer: Arc<dyn Indexer> = Arc::new(StubIndexer {
            id: IndexerId::new(1),
            name: "music".to_owned(),
            categories,
            outcome: StubOutcome::Releases(vec![music_release(
                "Nine Inch Nails - Ghosts I-IV (2008)",
                Some(14),
            )]),
            timeout: None,
        });
        let orchestrator = SearchOrchestrator::new(vec![indexer]);

        let outcome = orchestrator.search(music_query()).await;

        assert_eq!(1, outcome.ranked.len(), "the music release must rank");
        assert!(
            !outcome.ranked[0].score.is_disqualified(),
            "a codec-less lossless release must survive the targeted-search filter: {:?}",
            outcome.ranked[0].score,
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_served_tier_of_an_mp3_v0_title_is_mp3_v0() {
        let mp3_category = BTreeSet::from([IndexerCategory::MusicMP3]);
        let indexer: Arc<dyn Indexer> = Arc::new(StubIndexer {
            id: IndexerId::new(1),
            name: "music".to_owned(),
            categories: mp3_category.clone(),
            outcome: StubOutcome::Releases(vec![Release {
                categories: mp3_category.clone(),
                ..music_release("Artist - Album (2012) [MP3 V0]", Some(14))
            }]),
            timeout: None,
        });
        let base = music_query();
        let query = SearchQuery {
            categories: mp3_category,
            profile: QualityProfile {
                allowed: BTreeSet::from([
                    QualityTier::Flac,
                    QualityTier::Mp3_320,
                    QualityTier::Mp3_V0,
                ]),
                preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
                ..base.profile
            },
            ..base
        };

        let outcome = SearchOrchestrator::new(vec![indexer]).search(query).await;

        assert_eq!(
            vec![Some(QualityTier::Mp3_V0)],
            outcome
                .ranked
                .iter()
                .map(|ranked| ranked.tier)
                .collect::<Vec<_>>(),
            "a title stating MP3 V0 is served on the V0 rung",
        );
    }

    fn aged(title: &str, size_bytes: u64, seeders: Option<u32>, days_old: i64) -> Release {
        Release {
            published_at: Timestamp::now() - SignedDuration::from_hours(24 * days_old),
            ..release(title, size_bytes, seeders)
        }
    }

    type GoldenRow = (
        &'static str,
        u64,
        Option<u32>,
        &'static [i64],
        i32,
        [(&'static str, i32); 9],
    );

    const TORRENT_ONLY_GOLDEN: [GoldenRow; 11] = [
        (
            "India.2024.720p.WEB-DL.x264-PREF",
            100,
            Some(2),
            &[1],
            1065,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 50),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 5),
                ("source", 20),
                ("tier", 990),
            ],
        ),
        (
            "Alpha.2024.1080p.WEB-DL.x264-GRP",
            100,
            Some(300),
            &[1, 2],
            1040,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 20),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Bravo.2024.1080p.WEB-DL.x264-GRP",
            100,
            Some(150),
            &[2],
            1040,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 20),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Echo.2024.1080p.WEB-DL.x264-GRP",
            200,
            Some(10),
            &[2],
            1030,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 10),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Hotel.2024.720p.WEBRip.x264-GRP",
            100,
            Some(500),
            &[2],
            1030,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 20),
                ("source", 20),
                ("tier", 990),
            ],
        ),
        (
            "Delta.2024.1080p.WEB-DL.x264-GRP",
            100,
            Some(5),
            &[1],
            1025,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 5),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Echo.2024.1080p.WEB-DL.x264-GRP",
            100,
            None,
            &[1],
            1020,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 0),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Golf.2024.1080p.WEB-DL.x264-GRP",
            100,
            Some(0),
            &[1],
            1020,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 0),
                ("source", 20),
                ("tier", 1000),
            ],
        ),
        (
            "Charlie.2024.720p.WEB-DL.x264-GRP",
            100,
            Some(50),
            &[2],
            1020,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 10),
                ("source", 20),
                ("tier", 990),
            ],
        ),
        (
            "Foxtrot.2024.1080p.BluRay.x264-GRP",
            100,
            Some(900),
            &[1],
            -999_950,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 20),
                ("source", 30),
                ("tier", -1_000_000),
            ],
        ),
        (
            "Juliet some bootleg",
            100,
            Some(40),
            &[1],
            -999_990,
            [
                ("age", 0),
                ("disc_or_3d", 0),
                ("group", 0),
                ("language", 0),
                ("prerelease", 0),
                ("promo", 0),
                ("seeders", 10),
                ("source", 0),
                ("tier", -1_000_000),
            ],
        ),
    ];

    // A torrent-only search keeps exactly this order and these components:
    // nothing Usenet ranking adds reaches it.
    #[tokio::test(flavor = "current_thread")]
    async fn torrent_only_ranking_is_unchanged() {
        let alpha = StubIndexer::healthy(
            1,
            vec![
                aged("Golf.2024.1080p.WEB-DL.x264-GRP", 100, Some(0), 1),
                aged("Alpha.2024.1080p.WEB-DL.x264-GRP", 100, Some(150), 1),
                aged("Echo.2024.1080p.WEB-DL.x264-GRP", 100, None, 1),
                aged("Delta.2024.1080p.WEB-DL.x264-GRP", 100, Some(5), 45),
                aged("Foxtrot.2024.1080p.BluRay.x264-GRP", 100, Some(900), 1),
                aged("India.2024.720p.WEB-DL.x264-PREF", 100, Some(2), 1),
                aged("Juliet some bootleg", 100, Some(40), 1),
            ],
        );
        let beta = StubIndexer::healthy(
            2,
            vec![
                aged("Charlie.2024.720p.WEB-DL.x264-GRP", 100, Some(50), 2),
                aged("Alpha.2024.1080p.WEB-DL.x264-GRP", 100, Some(300), 3),
                aged("Bravo.2024.1080p.WEB-DL.x264-GRP", 100, Some(150), 45),
                aged("Echo.2024.1080p.WEB-DL.x264-GRP", 200, Some(10), 1),
                aged("Hotel.2024.720p.WEBRip.x264-GRP", 100, Some(500), 60),
            ],
        );
        let orchestrator = SearchOrchestrator::new(vec![alpha, beta]);
        let query = SearchQuery {
            preferred_groups: vec!["PREF".to_owned()],
            ..movies_query()
        };

        let outcome = orchestrator.search(query).await;

        let got: Vec<_> = outcome
            .ranked
            .iter()
            .map(|ranked| {
                (
                    ranked.release.title.as_str(),
                    ranked.release.size_bytes,
                    ranked.release.seeders,
                    ranked
                        .indexers
                        .iter()
                        .map(|indexer| indexer.row())
                        .collect::<Vec<_>>(),
                    ranked.score.total,
                    ranked
                        .score
                        .components
                        .iter()
                        .map(|(name, value)| (*name, *value))
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let expected: Vec<_> = TORRENT_ONLY_GOLDEN
            .iter()
            .map(|(title, size, seeders, indexers, total, components)| {
                (
                    *title,
                    *size,
                    *seeders,
                    indexers.to_vec(),
                    *total,
                    components.to_vec(),
                )
            })
            .collect();
        assert_eq!(
            expected, got,
            "a torrent-only search ranks exactly as pinned",
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_equal_score_puts_the_profiles_earlier_tier_then_the_original_clean_copy_first() {
        let indexer = StubIndexer::healthy(
            1,
            vec![
                usenet("Dune.2021.1080p.BluRay.x264-AAA", 100),
                usenet("Dune.2021.2160p.WEB-DL.DDP5.1.Hindi.English-BBB", 100),
                usenet("Dune.2021.2160p.WEBRip.x265-PSA", 100),
                usenet("Dune.2021.2160p.WEB-DL.DDP5.1-CCC", 100),
            ],
        );
        let four_k_first = vec![QualityTier::WebDl2160p, QualityTier::BluRay1080p];
        let query = movies_query();
        let query = SearchQuery {
            profile: QualityProfile {
                allowed: four_k_first.iter().copied().collect(),
                preferred_order: four_k_first,
                cutoff: QualityTier::WebDl2160p,
                ..query.profile
            },
            ..query
        };

        let outcome = SearchOrchestrator::new(vec![indexer]).search(query).await;

        assert_eq!(
            vec![
                ("Dune.2021.2160p.WEB-DL.DDP5.1-CCC", 1040),
                ("Dune.2021.2160p.WEB-DL.DDP5.1.Hindi.English-BBB", 1040),
                ("Dune.2021.2160p.WEBRip.x265-PSA", 1040),
                ("Dune.2021.1080p.BluRay.x264-AAA", 1040),
            ],
            outcome
                .ranked
                .iter()
                .map(|ranked| (ranked.release.title.as_str(), ranked.score.total))
                .collect::<Vec<_>>(),
            "at one score the profile's first tier leads, then a WEB-DL before a WEBRip, \
             then a copy naming no second language",
        );
    }

    fn usenet(title: &str, size_bytes: u64) -> Release {
        Release {
            download_url: Url::parse("https://indexer.example/getnzb/1.nzb")
                .expect("static NZB URL parses"),
            protocol: ReleaseProtocol::Usenet,
            ..aged(title, size_bytes, None, 400)
        }
    }

    async fn ranked_protocols(indexers: Vec<Arc<dyn Indexer>>) -> Vec<(String, ReleaseProtocol)> {
        SearchOrchestrator::new(indexers)
            .search(movies_query())
            .await
            .ranked
            .into_iter()
            .map(|ranked| (ranked.release.title, ranked.release.protocol))
            .collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_equal_score_puts_usenet_first() {
        let torrents = StubIndexer::healthy(
            1,
            vec![aged("Matrix.1999.1080p.WEB-DL.x264-AAA", 100, Some(150), 1)],
        );
        let usenet_indexer =
            StubIndexer::healthy(2, vec![usenet("Matrix.1999.1080p.WEB-DL.x264-ZZZ", 100)]);

        assert_eq!(
            vec![
                (
                    "Matrix.1999.1080p.WEB-DL.x264-ZZZ".to_owned(),
                    ReleaseProtocol::Usenet,
                ),
                (
                    "Matrix.1999.1080p.WEB-DL.x264-AAA".to_owned(),
                    ReleaseProtocol::Torrent,
                ),
            ],
            ranked_protocols(vec![torrents, usenet_indexer]).await,
            "the Usenet release ties the well-seeded torrent and ranks first",
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tie_order_puts_torrent_before_soulseek() {
        let soulseek = Release {
            protocol: ReleaseProtocol::Soulseek,
            ..aged("Matrix.1999.1080p.WEB-DL.x264-AAA", 100, None, 1)
        };
        let torrent = aged("Matrix.1999.1080p.WEB-DL.x264-ZZZ", 100, None, 1);
        let indexer = StubIndexer::healthy(1, vec![soulseek, torrent]);

        assert_eq!(
            vec![
                (
                    "Matrix.1999.1080p.WEB-DL.x264-ZZZ".to_owned(),
                    ReleaseProtocol::Torrent,
                ),
                (
                    "Matrix.1999.1080p.WEB-DL.x264-AAA".to_owned(),
                    ReleaseProtocol::Soulseek,
                ),
            ],
            ranked_protocols(vec![indexer]).await,
            "on a tie the torrent ranks before the Soulseek folder",
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_torrent_and_an_nzb_of_one_title_and_size_never_merge() {
        let torrents = StubIndexer::healthy(
            1,
            vec![aged(
                "Matrix.1999.1080p.WEB-DL.x264-FLUX",
                100,
                Some(150),
                1,
            )],
        );
        let usenet_indexer =
            StubIndexer::healthy(2, vec![usenet("Matrix.1999.1080p.WEB-DL.x264-FLUX", 100)]);

        let outcome = SearchOrchestrator::new(vec![torrents, usenet_indexer])
            .search(movies_query())
            .await;

        assert_eq!(
            vec![
                (ReleaseProtocol::Usenet, vec![2]),
                (ReleaseProtocol::Torrent, vec![1]),
            ],
            outcome
                .ranked
                .iter()
                .map(|ranked| (
                    ranked.release.protocol,
                    ranked
                        .indexers
                        .iter()
                        .map(|indexer| indexer.row())
                        .collect::<Vec<_>>(),
                ))
                .collect::<Vec<_>>(),
            "each copy stays its own candidate with its own indexer",
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn same_protocol_merge_is_unchanged() {
        let alpha = StubIndexer::healthy(
            1,
            vec![
                aged("Matrix.1999.1080p.WEB-DL.x264-FLUX", 100, Some(150), 1),
                usenet("Matrix.1999.720p.WEB-DL.x264-FLUX", 50),
            ],
        );
        let beta = StubIndexer::healthy(
            2,
            vec![
                aged("Matrix.1999.1080p.WEB-DL.x264-FLUX", 100, Some(300), 1),
                usenet("Matrix.1999.720p.WEB-DL.x264-FLUX", 50),
            ],
        );

        let outcome = SearchOrchestrator::new(vec![alpha, beta])
            .search(movies_query())
            .await;

        assert_eq!(
            vec![
                (ReleaseProtocol::Torrent, Some(300), vec![1, 2]),
                (ReleaseProtocol::Usenet, None, vec![1, 2]),
            ],
            outcome
                .ranked
                .iter()
                .map(|ranked| (
                    ranked.release.protocol,
                    ranked.release.seeders,
                    ranked
                        .indexers
                        .iter()
                        .map(|indexer| indexer.row())
                        .collect::<Vec<_>>(),
                ))
                .collect::<Vec<_>>(),
            "copies of one protocol still merge, keeping the most seeders",
        );
    }
}
