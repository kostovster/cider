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
mod test;
