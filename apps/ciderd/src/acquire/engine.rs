//! The shared acquisition engine.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::time::Instant;

use jiff::{SignedDuration, Timestamp};

use cider_core::{SearchCadence, SearchTurn};
use cider_download::CopyFault;
use cider_search::{Diagnosed, IndexerFailures, ReleaseSearchView, ReleaseView};
use cider_storage::repo::search_outcome::SAMPLE_TITLES;
use cider_storage::{SearchEnd, SourceNames, TargetSearchOutcome};

use super::query::{Unserviceable, pick};
use super::shared::UnmatchedSampler;
use super::strategy::{self, Candidate, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics};
use crate::search_budget::SEARCH_MONITORED_BUDGET;

enum Backoff {
    Clear,
    Damped { until: Timestamp },
    // The failure-history read failed — fail-closed, skip without grabbing.
    ReadError(cider_import::ImportError),
}

// Loop-only: the manual verbs never call this.
async fn backoff_gate<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    now: Timestamp,
) -> Backoff {
    match strategy.failure_history(sub).await {
        Ok(streak) => match streak.backoff_until() {
            Some(until) if now < until => Backoff::Damped { until },
            _ => Backoff::Clear,
        },
        Err(err) => Backoff::ReadError(err),
    }
}

/// The per-tick set of covered library-child ids already reserved by a grab this
/// tick, plus the season-pack rollback.
#[derive(Default)]
pub struct TickReservation {
    reserved: HashSet<i64>,
}

impl TickReservation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether any of `covered` is already reserved this tick.
    #[must_use]
    pub fn any_reserved(&self, covered: &[i64]) -> bool {
        covered.iter().any(|id| self.reserved.contains(id))
    }

    /// Reserve every covered id, atomically: reserves nothing and returns `false`
    /// if any is already reserved (a race a concurrent leg could lose).
    pub fn reserve(&mut self, covered: &[i64]) -> bool {
        if self.any_reserved(covered) {
            return false;
        }
        for &id in covered {
            self.reserved.insert(id);
        }
        true
    }

    /// Release every covered id.
    pub fn rollback(&mut self, covered: &[i64]) {
        for id in covered {
            self.reserved.remove(id);
        }
    }
}

/// Whether a scope is due for a re-search: never searched, or last searched at
/// least `min_recheck` ago. The `last_search_at` stamp is the throttle so a
/// perennially-unavailable scope is not re-searched every short tick.
#[must_use]
pub fn due_for_recheck(
    last_search_at: Option<Timestamp>,
    min_recheck: SignedDuration,
    now: Timestamp,
) -> bool {
    last_search_at.is_none_or(|last| now.duration_since(last) >= min_recheck)
}

// The single `is_wanted` call site; only the grabbing verbs reach it.
async fn wanted_gate<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    now: Timestamp,
) -> Result<bool, cider_import::ImportError> {
    strategy.is_wanted(sub, now).await
}

struct GrabInputs<'a, C> {
    sampler: &'a UnmatchedSampler,
    deadline: Option<std::time::Duration>,
    clock: &'a C,
}

struct Searched {
    at: Timestamp,
    end: SearchEnd,
}

impl Searched {
    fn new(at: Timestamp, outcome: TargetSearchOutcome, missed: SourceNames) -> Self {
        Self {
            at,
            end: SearchEnd::new(outcome, missed),
        }
    }
}

enum Picked {
    Grabbed,
    GrabFailed,
    Unwanted,
}

impl Picked {
    fn into_outcome(self, candidates: u32, release_title: String) -> TargetSearchOutcome {
        match self {
            Self::Grabbed => TargetSearchOutcome::Grabbed {
                candidates,
                release_title,
            },
            Self::GrabFailed => TargetSearchOutcome::GrabError {
                candidates,
                release_title,
            },
            Self::Unwanted => TargetSearchOutcome::UnwantedMidSearch {
                candidates,
                release_title,
            },
        }
    }
}

enum EmptyPick {
    NoCapableClient,
    Judged,
    Blocklisted,
    NotTheTarget,
}

// The record never touches `metrics`.
async fn grab_sub<S, C>(
    inputs: &GrabInputs<'_, C>,
    strategy: &S,
    sub: &S::SubScope,
    reservation: &mut TickReservation,
    metrics: &mut TickMetrics,
) where
    S: MediaAcquisition,
    C: Fn() -> Timestamp + Sync,
{
    if let Some(searched) = search_and_grab(inputs, strategy, sub, reservation, metrics).await {
        record_outcome(strategy, sub, &searched.end, searched.at).await;
    }
}

// Returns how the search ended, or `None` when the sub-scope was not searched (a pack already reserved its children), which releases a client takes could not be read, another run holds the grab claim, or its wanted state could not be re-read before the grab.
async fn search_and_grab<S, C>(
    inputs: &GrabInputs<'_, C>,
    strategy: &S,
    sub: &S::SubScope,
    reservation: &mut TickReservation,
    metrics: &mut TickMetrics,
) -> Option<Searched>
where
    S: MediaAcquisition,
    C: Fn() -> Timestamp + Sync,
{
    let (sampler, deadline, clock) = (inputs.sampler, inputs.deadline, inputs.clock);
    let covered = strategy.covered(sub);
    // Dedup: a pack that already reserved these children this tick makes the
    // per-child sub-scope a no-op rejection.
    if reservation.any_reserved(&covered) {
        metrics.rejected += 1;
        return None;
    }

    let at = clock();
    let diagnosed = match strategy.search(sub, deadline, at).await {
        Ok(diagnosed) => diagnosed,
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition search failed for a sub-scope");
            metrics.errored += 1;
            return Some(Searched::new(
                at,
                TargetSearchOutcome::SearchError,
                SourceNames::default(),
            ));
        }
    };
    sampler.observe(
        &mut metrics.unmatched,
        strategy.loop_kind(),
        || strategy.target_label(sub),
        &diagnosed.unmatched,
    );
    if let Some(unanswered) = unanswered(&diagnosed, metrics) {
        return Some(Searched::new(at, unanswered, SourceNames::default()));
    }
    let missed = diagnosed.failures.missed_sources();

    let releases = match releases_to_pick(diagnosed.value) {
        Ok(releases) => releases,
        Err(outcome) => {
            metrics.rejected += 1;
            return Some(Searched::new(at, outcome, missed));
        }
    };

    // A release no enabled client that builds takes cannot be grabbed: pass
    // over it before the pick, so it never fails a grab or damps the target.
    let unserviceable = match Unserviceable::among(&releases, |kind| strategy.accepts_any(kind))
        .await
    {
        Ok(unserviceable) => unserviceable,
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition could not read which releases a download client takes; skipping (fail-closed)");
            metrics.errored += 1;
            return None;
        }
    };

    // Reserve the covered children before the grab; a lost race rejects.
    if !reservation.reserve(&covered) {
        metrics.rejected += 1;
        return None;
    }

    let candidates = strategy::narrow(releases.len());
    let policy = strategy.match_policy(sub);
    let accept = |release: &ReleaseView| accepts(strategy, sub, policy, release);
    let fresh = |release: &ReleaseView| {
        accept(release) && !release.blocklisted() && !strategy.already_judged(sub, release)
    };
    // The blocklist verdict rides in on the search's `blocklisted` flag, so
    // a blocklist read failure is already an errored search above — never a pick
    // failure here.
    let Some(release) = pick(&releases, |release| {
        accept(release) && !strategy.already_judged(sub, release) && !unserviceable.refuses(release)
    }) else {
        let outcome = match log_empty_pick(strategy, sub, &releases, accept, fresh) {
            EmptyPick::NoCapableClient => TargetSearchOutcome::NoCapableClient { candidates },
            EmptyPick::Judged => TargetSearchOutcome::AllJudged { candidates },
            EmptyPick::Blocklisted => TargetSearchOutcome::AllBlocklisted { candidates },
            EmptyPick::NotTheTarget => TargetSearchOutcome::AllIdentityRejected {
                candidates,
                sample_titles: releases
                    .iter()
                    .take(SAMPLE_TITLES)
                    .map(|release| release.title.clone())
                    .collect(),
            },
        };
        reservation.rollback(&covered);
        metrics.rejected += 1;
        return Some(Searched::new(at, outcome, missed));
    };
    grab_picked(
        inputs,
        strategy,
        sub,
        release,
        &covered,
        reservation,
        metrics,
    )
    .await
    .map(|picked| {
        Searched::new(
            at,
            picked.into_outcome(candidates, release.title.clone()),
            missed,
        )
    })
}

fn unanswered(
    diagnosed: &Diagnosed<PlanOutcome>,
    metrics: &mut TickMetrics,
) -> Option<TargetSearchOutcome> {
    if !matches!(&diagnosed.value, PlanOutcome::Releases(releases) if releases.is_empty()) {
        return None;
    }
    // Each failed dial was already logged by the fan-out.
    if diagnosed.failures.every_indexer_failed() {
        metrics.errored += 1;
        return Some(TargetSearchOutcome::SearchError);
    }
    let sources = diagnosed.failures.unavailable_sources()?;
    metrics.rejected += 1;
    Some(TargetSearchOutcome::SourcesUnavailable { sources })
}

// Right before the grab the wanted gate is asked again: a search can take a minute or two.
async fn grab_picked<S, C>(
    inputs: &GrabInputs<'_, C>,
    strategy: &S,
    sub: &S::SubScope,
    release: &ReleaseView,
    covered: &[i64],
    reservation: &mut TickReservation,
    metrics: &mut TickMetrics,
) -> Option<Picked>
where
    S: MediaAcquisition,
    C: Fn() -> Timestamp + Sync,
{
    let clock = inputs.clock;
    // Claimed before the wanted gate's open-grab re-read, so no other run grabs
    // the title while this one waits for its grab.
    let Some(_claim) = strategy.storage().claim_grab(strategy.loop_kind(), covered) else {
        tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            "acquisition left a target another run is grabbing",
        );
        reservation.rollback(covered);
        metrics.rejected += 1;
        return None;
    };
    match wanted_gate(strategy, sub, clock()).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::info!(
                loop_kind = strategy.loop_kind(),
                library_target = %strategy.target_label(sub),
                "acquisition left a target that stopped being wanted during its search",
            );
            reservation.rollback(covered);
            metrics.rejected += 1;
            return Some(Picked::Unwanted);
        }
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition could not re-check the wanted state before a grab; skipping (fail-closed)");
            reservation.rollback(covered);
            metrics.errored += 1;
            return None;
        }
    }
    match strategy.record_grab(sub, release, clock()).await {
        Ok(()) => {
            metrics.grabbed += 1;
            Some(Picked::Grabbed)
        }
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), library_target = %strategy.target_label(sub), release_title = %cider_common::redact::log_excerpt(&release.title), error = %err, "acquisition could not grab the picked release");
            let refusal = err.copy_refusal();
            if let Some(refusal) = refusal
                && let Err(record_err) = strategy
                    .record_copy_refusal(sub, release, refusal.reason, clock())
                    .await
            {
                tracing::warn!(loop_kind = strategy.loop_kind(), error = %record_err, "acquisition could not record the refusal of a copy; it is not blocklisted for it");
            }
            // Pre-record backoff: stamp a `Failed` history row so the
            // damper sees this failure and stops re-grabbing the same target every
            // tick (the NoClient hot-loop). Best-effort — a failure to record it is
            // logged but never masks the original grab error, which already counted.
            //
            // A blocked egress target is exempt: it is operator
            // misconfiguration, not a release-quality signal, and the damper
            // outlives the fix — a target damped for up to 48h would stay
            // un-searched long after the URL is repaired. A Soulseek
            // peer's refusal is exempt too: a peer's fault never holds the album
            // back, and the refusal already counts against that copy.
            let peer_fault = refusal.is_some_and(|refusal| refusal.fault == CopyFault::Peer);
            if !peer_fault
                && !matches!(err, cider_import::ImportError::EgressBlocked { .. })
                && let Err(record_err) = strategy.record_grab_failure(sub, release, clock()).await
            {
                tracing::warn!(loop_kind = strategy.loop_kind(), error = %record_err, "acquisition could not record the grab failure for backoff; the target may re-grab next tick");
            }
            reservation.rollback(covered);
            metrics.errored += 1;
            Some(Picked::GrabFailed)
        }
    }
}

// Best-effort: a failure is logged and the verb carries on, its tally, grabs and stamps untouched.
async fn record_outcome<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    end: &SearchEnd,
    at: Timestamp,
) {
    if let Err(err) = strategy.record_search_outcome(sub, end, at).await {
        tracing::warn!(loop_kind = strategy.loop_kind(), library_target = %strategy.target_label(sub), outcome = end.outcome().reason().as_str(), error = %err, "acquisition could not record how a search ended; carrying on");
    }
}

fn releases_to_pick(found: PlanOutcome) -> Result<Vec<ReleaseView>, TargetSearchOutcome> {
    match found {
        PlanOutcome::Releases(releases) if !releases.is_empty() => Ok(releases),
        PlanOutcome::Releases(_) => Err(TargetSearchOutcome::NoResults),
        PlanOutcome::Blocked => Err(TargetSearchOutcome::AvailabilityBlocked),
        PlanOutcome::Refused {
            candidates,
            sample_titles,
        } => Err(TargetSearchOutcome::AllIdentityRejected {
            candidates: strategy::narrow(candidates),
            sample_titles,
        }),
        PlanOutcome::Unconfirmed { candidates } => Err(TargetSearchOutcome::Unconfirmed {
            candidates: strategy::narrow(candidates),
        }),
        PlanOutcome::NoneAcceptable { candidates } => Err(TargetSearchOutcome::AllRefused {
            candidates: strategy::narrow(candidates),
        }),
    }
}

fn log_empty_pick<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    releases: &[ReleaseView],
    accept: impl Fn(&ReleaseView) -> bool,
    fresh: impl Fn(&ReleaseView) -> bool,
) -> EmptyPick {
    // A fresh candidate left ungrabbed is one no enabled client that builds
    // takes; it is named first because adding or fixing a client is what lets
    // the target grab.
    if releases.iter().any(fresh) {
        tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates = releases.len(),
            "acquisition left every acceptable candidate ungrabbed: no enabled download client that builds takes the transport it is sent over",
        );
        EmptyPick::NoCapableClient
    } else if releases
        .iter()
        .any(|release| accept(release) && !release.blocklisted())
    {
        tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates = releases.len(),
            "acquisition left every acceptable candidate ungrabbed: each was already judged for this target",
        );
        EmptyPick::Judged
    } else if releases.iter().any(&accept) {
        tracing::debug!(
            loop_kind = strategy.loop_kind(),
            candidates = releases.len(),
            "acquisition found every acceptable candidate blocklisted",
        );
        EmptyPick::Blocklisted
    } else {
        // A match predicate too strict looks exactly like "the trackers
        // published nothing" without this line, which is how a
        // rejected-everything movie loop reads as a quiet miss.
        tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates = releases.len(),
            "acquisition rejected every candidate as not the wanted release",
        );
        EmptyPick::NotTheTarget
    }
}

fn accepts<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    policy: MatchPolicy,
    release: &ReleaseView,
) -> bool {
    match policy {
        MatchPolicy::TrustTargetedQuery => true,
        MatchPolicy::RetainByMatches => {
            let parsed = cider_parser::parse(&release.title);
            strategy.matches(sub, Candidate::of(release, &parsed))
        }
    }
}

// A sub-scope passed over here is not stamped, so a later tick retries it.
async fn loop_takes_up<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    cadence: SearchCadence,
    visit: SearchTurn,
    now: Timestamp,
) -> Option<SearchTurn> {
    let turn = cadence.takes_up(&strategy.searched_items(sub, now), visit, now)?;
    match wanted_gate(strategy, sub, now).await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not determine wanted state; skipping");
            return None;
        }
    }
    // The per-target failure backoff: a wanted target that has been
    // failing damps its re-grabs (loop-only — the manual verbs bypass it), so a
    // still-actionable sibling decides the scope's cadence.
    match backoff_gate(strategy, sub, now).await {
        Backoff::Clear => Some(turn),
        Backoff::Damped { until } => {
            tracing::debug!(loop_kind = strategy.loop_kind(), until = %until, "acquisition loop backing off a recently-failing target; skipping");
            None
        }
        Backoff::ReadError(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not read failure history; skipping (fail-closed)");
            None
        }
    }
}

// A tick that cannot read its sources is skipped, as one with none is.
async fn asks_a_source<S: MediaAcquisition>(strategy: &S) -> bool {
    strategy.asks_a_source().await.unwrap_or_else(|err| {
        tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not read its sources; skipping this tick");
        false
    })
}

// `None` when the scope is neither due nor holds an item owed a search at once.
async fn visit<S: MediaAcquisition>(
    strategy: &S,
    scope: &S::Scope,
    min_recheck: SignedDuration,
    now: Timestamp,
) -> Option<SearchTurn> {
    if due_for_recheck(strategy.last_search_at(scope), min_recheck, now) {
        return Some(SearchTurn::Scheduled);
    }
    match strategy.owes_retry(scope, now).await {
        Ok(owed) => owed.then_some(SearchTurn::OutOfTurn),
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not read the searches a scope is owed at once; leaving it to its recheck");
            None
        }
    }
}

/// One automatic search/grab tick over the monitored scopes, returning its
/// metrics (also logged). A tick whose search would ask no source does
/// nothing; a scope searched within `min_recheck` and owed no search at once,
/// a sub-scope the [`SearchCadence`] over it does not take up on that visit, and
/// every sub-scope past the strategy's per-tick cap is skipped, unsearched and
/// unstamped; `clock` is read as the tick goes, never once for the whole tick.
pub async fn run_loop<S, C>(strategy: &S, min_recheck: SignedDuration, clock: C) -> TickMetrics
where
    S: MediaAcquisition,
    C: Fn() -> Timestamp + Send + Sync,
{
    if !asks_a_source(strategy).await {
        return TickMetrics::default();
    }
    let scopes = match strategy.scopes(clock()).await {
        Ok(scopes) => scopes,
        Err(err) => {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not list monitored scopes");
            return TickMetrics::default();
        }
    };

    let cadence = SearchCadence::new(min_recheck);
    let cap = strategy.tick_cap();
    let mut metrics = TickMetrics::default();
    let sampler = UnmatchedSampler::new();
    let mut skipped = 0_usize;
    let total = scopes.len();
    for scope in &scopes {
        if reached(cap, &metrics) {
            skipped += 1;
            continue;
        }
        let reached_at = clock();
        let Some(visit) = visit(strategy, scope, min_recheck, reached_at).await else {
            skipped += 1;
            continue;
        };
        let subs = match strategy.plan(scope, reached_at).await {
            Ok(subs) => subs,
            Err(err) => {
                tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not plan a scope; skipping this tick");
                skipped += 1;
                continue;
            }
        };
        let mut reservation = TickReservation::new();
        // Scheduled once any sub-scope was taken up on its interval, so a visit
        // that searched only what was owed never restarts the scope's throttle.
        let mut searched = None;
        for sub in &subs {
            let turn = if reached(cap, &metrics) {
                None
            } else {
                loop_takes_up(strategy, sub, cadence, visit, clock()).await
            };
            let Some(turn) = turn else {
                skipped += 1;
                continue;
            };
            if searched != Some(SearchTurn::Scheduled) {
                searched = Some(turn);
            }
            metrics.considered += 1;
            let inputs = GrabInputs {
                sampler: &sampler,
                deadline: None,
                clock: &clock,
            };
            grab_sub(&inputs, strategy, sub, &mut reservation, &mut metrics).await;
            if let Err(err) = strategy.mark_sub_searched(sub, clock()).await {
                tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not stamp a searched item's last_search_at");
            }
        }
        if let Some(turn) = searched
            && let Err(err) = strategy.mark_searched(scope, turn, clock()).await
        {
            tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "acquisition loop could not stamp last_search_at");
        }
    }

    tracing::info!(
        loop_kind = strategy.loop_kind(),
        considered = metrics.considered,
        grabbed = metrics.grabbed,
        rejected = metrics.rejected,
        errored = metrics.errored,
        unmatched = metrics.unmatched,
        skipped = skipped,
        scopes = total,
        "acquisition search tick complete",
    );
    metrics
}

fn reached(cap: Option<NonZeroUsize>, metrics: &TickMetrics) -> bool {
    cap.is_some_and(|cap| cap.get() <= metrics.considered)
}

// How long past its budget a search-missing run may spend recording the
// targets it did not reach: it comes out of the slack between
// `SEARCH_MONITORED_BUDGET` and the router's time limit, so a store slow to take
// writes cannot let that limit answer the run with a 503.
const UNREACHED_RECORD_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// A clock that reads `start` now and advances with the process's monotonic
/// clock from then on, saturating at the latest representable instant.
pub fn advancing_from(start: Timestamp) -> impl Fn() -> Timestamp + Send + Sync + use<> {
    let origin = Instant::now();
    move || {
        SignedDuration::try_from(origin.elapsed())
            .ok()
            .and_then(|elapsed| start.checked_add(elapsed).ok())
            .unwrap_or(Timestamp::MAX)
    }
}

/// The manual search-missing trigger for one scope: no recheck throttle (an
/// explicit action always searches), still gated on the wanted predicate,
/// bounded by one aggregate `budget`. Returns the tally.
///
/// `budget` is counted from the verb's start: once it is spent the remaining
/// wanted sub-scopes are not searched — they are counted
/// [`TickMetrics::unreached`] and left for the automatic loop. `budget` does
/// not bound a grab.
///
/// # Errors
/// Propagates the plan or wanted-check error.
pub async fn run_search_missing<S, C>(
    strategy: &S,
    scope: &S::Scope,
    // `clock` is read as the run goes, so a late grab carries its own time rather than the run's start — the time the reconciler's stall timer measures from.
    clock: C,
    budget: std::time::Duration,
) -> Result<TickMetrics, cider_import::ImportError>
where
    S: MediaAcquisition,
    C: Fn() -> Timestamp + Send + Sync,
{
    let started = tokio::time::Instant::now();
    let subs = strategy.plan(scope, clock()).await?;
    let sampler = UnmatchedSampler::new();
    let mut reservation = TickReservation::new();
    let mut metrics = TickMetrics::default();
    let mut unrecorded = 0_usize;
    for sub in &subs {
        let now = clock();
        if !wanted_gate(strategy, sub, now).await? {
            continue;
        }
        let left = budget.saturating_sub(started.elapsed());
        if left.is_zero() {
            metrics.unreached += 1;
            let record_left = budget
                .saturating_add(UNREACHED_RECORD_WINDOW)
                .saturating_sub(started.elapsed());
            let unreached_end = SearchEnd::from(TargetSearchOutcome::Unreached);
            let unreached = record_outcome(strategy, sub, &unreached_end, now);
            if tokio::time::timeout(record_left, unreached).await.is_err() {
                unrecorded += 1;
            }
            continue;
        }
        metrics.considered += 1;
        let inputs = GrabInputs {
            sampler: &sampler,
            deadline: Some(left),
            clock: &clock,
        };
        grab_sub(&inputs, strategy, sub, &mut reservation, &mut metrics).await;
    }
    if 0 < metrics.unreached {
        tracing::info!(
            loop_kind = strategy.loop_kind(),
            considered = metrics.considered,
            unreached = metrics.unreached,
            unrecorded,
            budget_secs = budget.as_secs(),
            "search-missing spent its budget before reaching every wanted target; the automatic loop searches the rest",
        );
    }
    Ok(metrics)
}

/// The operator ranked picker for one scope; it grabs nothing.
///
/// Never consults the wanted predicate: searches every planned sub-scope within
/// the aggregate deadline and returns the ranked releases and every indexer
/// that failed or timed out.
///
/// # Errors
/// Propagates the plan error; a failed sub-scope search is skipped.
pub async fn run_ranked_search<S: MediaAcquisition>(
    strategy: &S,
    scope: &S::Scope,
    now: Timestamp,
) -> Result<ReleaseSearchView, cider_import::ImportError> {
    let subs = strategy.plan(scope, now).await?;
    let mut ranked: Vec<ReleaseView> = Vec::new();
    let mut failures = IndexerFailures::default();
    for sub in &subs {
        let diagnosed = match strategy
            .search(sub, Some(SEARCH_MONITORED_BUDGET), now)
            .await
        {
            Ok(diagnosed) => diagnosed,
            Err(err) => {
                tracing::warn!(loop_kind = strategy.loop_kind(), error = %err, "ranked search failed for a sub-scope; continuing");
                continue;
            }
        };
        failures = failures.merge(diagnosed.failures);
        let PlanOutcome::Releases(releases) = diagnosed.value else {
            continue;
        };
        let policy = strategy.match_policy(sub);
        let candidates = releases.len();
        let retained = ranked.len();
        ranked.extend(
            releases
                .into_iter()
                .filter(|release| accepts(strategy, sub, policy, release)),
        );
        // The picker's twin of the grab path's line: an empty picker must say
        // when the match predicate refused every release, or a predicate that is
        // too strict reads exactly like trackers that published nothing.
        if 0 < candidates && ranked.len() == retained {
            tracing::info!(
                loop_kind = strategy.loop_kind(),
                library_target = %strategy.target_label(sub),
                candidates,
                "ranked search rejected every candidate as not the wanted release",
            );
        }
    }
    cider_search::rank_releases(&mut ranked);
    Ok(ReleaseSearchView::new(ranked, failures))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use jiff::{SignedDuration, Timestamp};
    use tokio::sync::oneshot;

    use cider_core::{ReleaseProtocol, SearchTurn, SearchedItem, Sought};
    use cider_download::CopyFault;
    use cider_download::ReleaseUrlKind;
    use cider_search::{Diagnosed, IndexerFailures, ReleaseView, ReleaseViewParts, ScoreView};
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        ConsecutiveFailures, NewBlocklistEntry, SearchEnd, SourceCause, SourceNames, Storage,
        TargetSearchOutcome,
    };

    use super::{
        TickReservation, advancing_from, due_for_recheck, run_loop, run_ranked_search,
        run_search_missing,
    };
    use crate::acquire::strategy::{
        Candidate, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
    };
    use crate::search_budget::SEARCH_MONITORED_BUDGET;

    fn release(release_id: &str, title: &str, score: i32) -> ReleaseView {
        release_over(
            &format!("magnet:?xt=urn:btih:{release_id}"),
            ReleaseProtocol::Torrent,
            release_id,
            title,
            score,
        )
    }

    fn usenet(release_id: &str, title: &str, score: i32) -> ReleaseView {
        release_over(
            &format!("http://indexer.example/getnzb/{release_id}"),
            ReleaseProtocol::Usenet,
            release_id,
            title,
            score,
        )
    }

    fn torrent_file(release_id: &str, title: &str, score: i32) -> ReleaseView {
        release_over(
            &format!("http://tracker.example/{release_id}.torrent"),
            ReleaseProtocol::Torrent,
            release_id,
            title,
            score,
        )
    }

    fn unseeded(release_id: &str, title: &str, score: i32) -> ReleaseView {
        let mut magnet = release(release_id, title, score);
        magnet.seeders = Some(0);
        magnet
    }

    fn soulseek(release_id: &str, title: &str, score: i32) -> ReleaseView {
        let mut folder = release_over(
            &format!("slsk://peer/Music%2F{release_id}"),
            ReleaseProtocol::Soulseek,
            release_id,
            title,
            score,
        );
        folder.seeders = None;
        folder
    }

    const PRODUCTION_CLIENTS: [ReleaseUrlKind; 3] = [
        ReleaseUrlKind::Magnet,
        ReleaseUrlKind::TorrentFile,
        ReleaseUrlKind::PeerFolder,
    ];

    fn release_over(
        download_url: &str,
        protocol: ReleaseProtocol,
        release_id: &str,
        title: &str,
        score: i32,
    ) -> ReleaseView {
        ReleaseView::from_parts(ReleaseViewParts {
            release_id: release_id.to_owned(),
            title: title.to_owned(),
            download_url: download_url.to_owned(),
            protocol,
            size_bytes: 1,
            seeders: Some(1),
            leechers: None,
            quality: "web-dl-1080p".to_owned(),
            published_at: 0,
            categories: vec![2040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: ScoreView {
                total: score,
                components: BTreeMap::new(),
            },
            source_signals: None,
            expected_audio_count: None,
            blocklisted: false,
        })
    }

    #[derive(Clone)]
    enum Canned {
        Releases(Vec<ReleaseView>),
        Blocked,
        Refused(Vec<String>),
        Unconfirmed(usize),
        Fail,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OutcomeStore {
        Accepting,
        Refusing,
        Stalling,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedOutcome {
        covered: Vec<i64>,
        outcome: TargetSearchOutcome,
        missed: SourceNames,
        at: Timestamp,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct FailedGrabRecord {
        copy_refusals: Vec<String>,
        backoff_failures: usize,
    }

    const NEVER_SEARCHED: SearchedItem = SearchedItem {
        last_search_at: None,
        sought: Sought::Missing {
            since: Timestamp::UNIX_EPOCH,
        },
        owes_retry: false,
    };

    #[derive(Clone)]
    struct FakeSub {
        covered: Vec<i64>,
        item: SearchedItem,
        wanted: bool,
        unwanted_once_searched: bool,
        // Stops being wanted once a grab of it is recorded, as an open grab
        // ends a real target's wanted state.
        unwanted_once_grabbed: bool,
        policy: MatchPolicy,
        canned: Canned,
    }

    // A test clock the engine reads and the fake search advances, so a tick can span hours of simulated time without sleeping.
    struct TestClock {
        secs: AtomicI64,
    }

    impl TestClock {
        const fn starting_at(secs: i64) -> Self {
            Self {
                secs: AtomicI64::new(secs),
            }
        }

        fn now(&self) -> Timestamp {
            at(self.secs.load(Ordering::Relaxed))
        }

        fn advance(&self, by: SignedDuration) {
            self.secs.fetch_add(by.as_secs(), Ordering::Relaxed);
        }
    }

    struct FakeStrategy<'storage> {
        storage: &'storage Storage,
        subs: Vec<FakeSub>,
        scope_count: usize,
        clock: TestClock,
        search_takes: SignedDuration,
        search_waits: std::time::Duration,
        deadlines: Mutex<Vec<Option<std::time::Duration>>>,
        stamps: Mutex<Vec<Timestamp>>,
        turns: Mutex<Vec<SearchTurn>>,
        // `None` when reading the owed retries fails.
        owes_retry: Option<bool>,
        sub_stamps: Mutex<Vec<(Vec<i64>, Timestamp)>>,
        grab_times: Mutex<Vec<Timestamp>>,
        searched: AtomicBool,
        last_search_at: Option<Timestamp>,
        is_wanted_calls: AtomicUsize,
        mark_searched_calls: AtomicUsize,
        failure_history_calls: AtomicUsize,
        record_grab_failure_calls: AtomicUsize,
        copy_refusals: Mutex<Vec<String>>,
        grabbed: Mutex<Vec<String>>,
        record_grab_fails: bool,
        grab_error: fn() -> cider_import::ImportError,
        plan_fails: bool,
        failure: ConsecutiveFailures,
        recorded_failure: Mutex<Option<ConsecutiveFailures>>,
        failure_read_fails: bool,
        judged: Vec<&'static str>,
        outcomes: Mutex<Vec<RecordedOutcome>>,
        outcome_store: OutcomeStore,
        // `None` when reading the clients fails.
        takes: Option<Vec<ReleaseUrlKind>>,
        // The first grab says it has started, then waits for its release, so a
        // second run can overlap it.
        first_grab_parks: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
        tick_cap: Option<NonZeroUsize>,
        failures: IndexerFailures,
    }

    impl<'storage> FakeStrategy<'storage> {
        fn new(storage: &'storage Storage, subs: Vec<FakeSub>) -> Self {
            Self {
                storage,
                subs,
                scope_count: 1,
                clock: TestClock::starting_at(10_000),
                search_takes: SignedDuration::ZERO,
                search_waits: std::time::Duration::ZERO,
                deadlines: Mutex::new(Vec::new()),
                stamps: Mutex::new(Vec::new()),
                turns: Mutex::new(Vec::new()),
                owes_retry: Some(false),
                sub_stamps: Mutex::new(Vec::new()),
                grab_times: Mutex::new(Vec::new()),
                searched: AtomicBool::new(false),
                last_search_at: None,
                is_wanted_calls: AtomicUsize::new(0),
                mark_searched_calls: AtomicUsize::new(0),
                failure_history_calls: AtomicUsize::new(0),
                record_grab_failure_calls: AtomicUsize::new(0),
                copy_refusals: Mutex::new(Vec::new()),
                grabbed: Mutex::new(Vec::new()),
                record_grab_fails: false,
                grab_error: boom,
                plan_fails: false,
                failure: ConsecutiveFailures::none(),
                recorded_failure: Mutex::new(None),
                failure_read_fails: false,
                judged: Vec::new(),
                outcomes: Mutex::new(Vec::new()),
                outcome_store: OutcomeStore::Accepting,
                takes: Some(vec![
                    ReleaseUrlKind::Magnet,
                    ReleaseUrlKind::TorrentFile,
                    ReleaseUrlKind::NzbFile,
                    ReleaseUrlKind::PeerFolder,
                ]),
                first_grab_parks: Mutex::new(None),
                tick_cap: None,
                failures: IndexerFailures::default(),
            }
        }
    }

    fn boom() -> cider_import::ImportError {
        cider_import::ImportError::Storage(cider_storage::StorageError::PoolInit(
            "fake failure".to_owned(),
        ))
    }

    #[async_trait]
    impl MediaAcquisition for FakeStrategy<'_> {
        type Scope = ();
        type SubScope = FakeSub;

        fn loop_kind(&self) -> &'static str {
            "fake"
        }

        fn tick_cap(&self) -> Option<NonZeroUsize> {
            self.tick_cap
        }

        async fn asks_a_source(&self) -> Result<bool, cider_import::ImportError> {
            Ok(true)
        }

        fn storage(&self) -> &Storage {
            self.storage
        }

        async fn scopes(&self, _now: Timestamp) -> Result<Vec<()>, cider_import::ImportError> {
            Ok(vec![(); self.scope_count])
        }

        fn last_search_at(&self, _scope: &()) -> Option<Timestamp> {
            self.last_search_at
        }

        async fn owes_retry(
            &self,
            _scope: &(),
            _now: Timestamp,
        ) -> Result<bool, cider_import::ImportError> {
            self.owes_retry.ok_or_else(boom)
        }

        async fn mark_searched(
            &self,
            _scope: &(),
            turn: SearchTurn,
            now: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            self.mark_searched_calls.fetch_add(1, Ordering::Relaxed);
            self.stamps.lock().unwrap().push(now);
            self.turns.lock().unwrap().push(turn);
            Ok(())
        }

        fn searched_items(&self, sub: &FakeSub, _now: Timestamp) -> Vec<SearchedItem> {
            vec![sub.item]
        }

        async fn mark_sub_searched(
            &self,
            sub: &FakeSub,
            now: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            self.sub_stamps
                .lock()
                .unwrap()
                .push((sub.covered.clone(), now));
            Ok(())
        }

        async fn plan(
            &self,
            _scope: &(),
            _now: Timestamp,
        ) -> Result<Vec<FakeSub>, cider_import::ImportError> {
            if self.plan_fails {
                return Err(boom());
            }
            Ok(self.subs.clone())
        }

        fn covered(&self, sub: &FakeSub) -> Vec<i64> {
            sub.covered.clone()
        }

        fn target_label(&self, sub: &FakeSub) -> String {
            format!("fake sub {:?}", sub.covered)
        }

        fn match_policy(&self, sub: &FakeSub) -> MatchPolicy {
            sub.policy
        }

        fn matches(&self, _sub: &FakeSub, candidate: Candidate<'_>) -> bool {
            let parsed = candidate.parsed;
            // The retain-by-matches fake accepts only a parsed season pack (a
            // named season, no episode) — mirroring TV `is_season_pack`.
            parsed.season.is_some() && parsed.episodes.is_empty()
        }

        fn already_judged(&self, _sub: &FakeSub, release: &ReleaseView) -> bool {
            self.judged.contains(&release.release_id.as_str())
        }

        async fn accepts_any(
            &self,
            kind: ReleaseUrlKind,
        ) -> Result<bool, cider_import::ImportError> {
            self.takes
                .as_ref()
                .map(|takes| takes.contains(&kind))
                .ok_or_else(boom)
        }

        async fn is_wanted(
            &self,
            sub: &FakeSub,
            _now: Timestamp,
        ) -> Result<bool, cider_import::ImportError> {
            self.is_wanted_calls.fetch_add(1, Ordering::Relaxed);
            Ok(sub.wanted
                && !(sub.unwanted_once_searched && self.searched.load(Ordering::Relaxed))
                && (!sub.unwanted_once_grabbed || self.grabbed.lock().unwrap().is_empty()))
        }

        async fn failure_history(
            &self,
            _sub: &FakeSub,
        ) -> Result<ConsecutiveFailures, cider_import::ImportError> {
            self.failure_history_calls.fetch_add(1, Ordering::Relaxed);
            if self.failure_read_fails {
                return Err(boom());
            }
            // A pre-record failure stamped this tick shadows the canned `failure`,
            // so a later tick sees the damping the engine just recorded.
            Ok(self
                .recorded_failure
                .lock()
                .unwrap()
                .unwrap_or(self.failure))
        }

        async fn search(
            &self,
            sub: &FakeSub,
            deadline: Option<std::time::Duration>,
            _now: Timestamp,
        ) -> Result<Diagnosed<PlanOutcome>, cider_import::ImportError> {
            self.deadlines.lock().unwrap().push(deadline);
            if !self.search_waits.is_zero() {
                let waits = deadline.map_or(self.search_waits, |left| left.min(self.search_waits));
                tokio::time::advance(waits).await;
            }
            self.clock.advance(self.search_takes);
            self.searched.store(true, Ordering::Relaxed);
            let value = match &sub.canned {
                // Model the real search seam: ONE blocklist full-set read per
                // search, stamped onto every candidate it returns — exactly what
                // `SearchService::search_targeted_diagnosed` does. The engine's
                // `pick` then reads only the stamped flag.
                Canned::Releases(releases) => {
                    let blocklisted = self.storage.blocklist().release_ids().await?;
                    PlanOutcome::Releases(
                        releases
                            .iter()
                            .map(|release| {
                                release
                                    .clone()
                                    .with_blocklisted(blocklisted.contains(&release.release_id))
                            })
                            .collect(),
                    )
                }
                Canned::Blocked => PlanOutcome::Blocked,
                Canned::Refused(titles) => PlanOutcome::Refused {
                    candidates: titles.len(),
                    sample_titles: titles.clone(),
                },
                Canned::Unconfirmed(candidates) => PlanOutcome::Unconfirmed {
                    candidates: *candidates,
                },
                Canned::Fail => return Err(boom()),
            };
            Ok(Diagnosed {
                value,
                unmatched: Vec::new(),
                failures: self.failures.clone(),
            })
        }

        async fn record_grab(
            &self,
            _sub: &FakeSub,
            release: &ReleaseView,
            now: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            if self.record_grab_fails {
                return Err((self.grab_error)());
            }
            let parked = self.first_grab_parks.lock().unwrap().take();
            if let Some((started, release)) = parked {
                started
                    .send(())
                    .expect("the test waits for the grab to start");
                release.await.expect("the test releases the parked grab");
            }
            self.grabbed
                .lock()
                .unwrap()
                .push(release.release_id.clone());
            self.grab_times.lock().unwrap().push(now);
            Ok(())
        }

        async fn record_grab_failure(
            &self,
            _sub: &FakeSub,
            _release: &ReleaseView,
            now: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            self.record_grab_failure_calls
                .fetch_add(1, Ordering::Relaxed);
            // Model the real strategies: stamp a one-failure streak at `now` so the
            // next tick's `failure_history` damps the target.
            *self.recorded_failure.lock().unwrap() = Some(ConsecutiveFailures::since(1, now));
            Ok(())
        }

        async fn record_copy_refusal(
            &self,
            _sub: &FakeSub,
            _release: &ReleaseView,
            reason: &str,
            _now: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            self.copy_refusals.lock().unwrap().push(reason.to_owned());
            Ok(())
        }

        async fn record_search_outcome(
            &self,
            sub: &FakeSub,
            end: &SearchEnd,
            at: Timestamp,
        ) -> Result<(), cider_import::ImportError> {
            match self.outcome_store {
                OutcomeStore::Accepting => {}
                OutcomeStore::Refusing => return Err(boom()),
                OutcomeStore::Stalling => std::future::pending().await,
            }
            self.outcomes.lock().unwrap().push(RecordedOutcome {
                covered: sub.covered.clone(),
                outcome: end.outcome().clone(),
                missed: end.missed().clone(),
                at,
            });
            Ok(())
        }
    }

    fn blind_sub(covered: Vec<i64>, canned: Canned) -> FakeSub {
        FakeSub {
            covered,
            item: NEVER_SEARCHED,
            wanted: true,
            unwanted_once_searched: false,
            unwanted_once_grabbed: false,
            policy: MatchPolicy::TrustTargetedQuery,
            canned,
        }
    }

    #[test]
    fn advancing_from_starts_at_its_anchor_and_never_goes_back() {
        let clock = advancing_from(at(1_000));
        let first = clock();
        let second = clock();
        assert!(at(1_000) <= first, "the clock starts at its anchor");
        assert!(first <= second, "the clock never goes back");
    }

    #[test]
    fn advancing_from_saturates_at_the_latest_instant() {
        let clock = advancing_from(Timestamp::MAX);
        assert_eq!(
            Timestamp::MAX,
            clock(),
            "the clock saturates instead of overflowing",
        );
    }

    #[tokio::test]
    async fn a_title_whose_grab_is_in_flight_is_not_grabbed_by_an_overlapping_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
        );
        sub.unwanted_once_grabbed = true;
        let strategy = FakeStrategy::new(&storage, vec![sub]);
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        *strategy.first_grab_parks.lock().unwrap() = Some((started_tx, release_rx));

        let loop_run = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000));
        let overlapping = async {
            started_rx.await.expect("the loop's grab starts");
            let metrics =
                run_search_missing(&strategy, &(), || at(10_000), SEARCH_MONITORED_BUDGET)
                    .await
                    .expect("search-missing");
            release_tx.send(()).expect("the loop's grab is parked");
            metrics
        };
        let (loop_metrics, overlapping_metrics) = tokio::join!(loop_run, overlapping);

        assert_eq!(
            ((1, 0), vec!["r1".to_owned()]),
            (
                (loop_metrics.grabbed, overlapping_metrics.grabbed),
                strategy.grabbed.lock().unwrap().clone()
            ),
            "only the run whose grab was in flight grabs the title",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_grabs_a_wanted_sub_and_stamps_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics
        );
        assert_eq!(vec!["r1"], *strategy.grabbed.lock().unwrap());
        assert_eq!(1, strategy.mark_searched_calls.load(Ordering::Relaxed));
        storage.close().await;
    }

    #[tokio::test]
    async fn a_capped_tick_leaves_the_sub_scopes_past_its_cap_unsearched_and_unstamped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let subs = (1..=3)
            .map(|id| blind_sub(vec![id], Canned::Releases(Vec::new())))
            .collect();
        let mut strategy = FakeStrategy::new(&storage, subs);
        strategy.scope_count = 2;
        strategy.tick_cap = NonZeroUsize::new(2);

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 2,
                    rejected: 2,
                    ..TickMetrics::default()
                },
                vec![vec![1], vec![2]],
                1,
            ),
            (
                metrics,
                strategy
                    .sub_stamps
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(covered, _at)| covered.clone())
                    .collect::<Vec<_>>(),
                strategy.mark_searched_calls.load(Ordering::Relaxed),
            ),
            "the tick takes the first two sub-scopes, stamps only them and their scope, and \
             leaves the third and the second scope for the next tick",
        );
        storage.close().await;
    }

    // A backlog tick can run for hours. Every write for a scope must carry the
    // time the engine acted on it, never the instant the tick began: otherwise
    // every scope searched late in a long tick is overdue for a re-search the
    // moment the tick ends, and its grabs look hours old to the reconciler.
    #[tokio::test]
    async fn loop_times_each_scope_by_when_it_was_searched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.scope_count = 2;
        strategy.search_takes = SignedDuration::from_hours(3);

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || {
            strategy.clock.now()
        })
        .await;

        assert_eq!(2, metrics.grabbed, "each scope grabs its release");
        assert_eq!(
            vec![at(20_800), at(31_600)],
            *strategy.grab_times.lock().unwrap(),
            "each grab carries the moment it was recorded, after its search",
        );
        assert_eq!(
            vec![at(20_800), at(31_600)],
            *strategy.stamps.lock().unwrap(),
            "each scope is stamped when its search finished",
        );
        let tick_end = strategy.clock.now();
        assert!(
            strategy
                .stamps
                .lock()
                .unwrap()
                .iter()
                .all(|stamp| !due_for_recheck(
                    Some(*stamp),
                    SignedDuration::from_hours(4),
                    tick_end
                )),
            "a six-hour tick leaves no scope due again under a four-hour floor",
        );
        storage.close().await;
    }

    // A grab failure starts the backoff window, so it too must carry the moment
    // the grab failed rather than the time its sub-scope was taken up.
    #[tokio::test]
    async fn loop_records_a_grab_failure_at_the_moment_it_happens() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;
        strategy.search_takes = SignedDuration::from_hours(3);

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || {
            strategy.clock.now()
        })
        .await;

        assert_eq!(1, metrics.errored, "the grab fails");
        assert_eq!(
            Some(ConsecutiveFailures::since(1, at(20_800))),
            *strategy.recorded_failure.lock().unwrap(),
            "the failure is recorded when the grab failed, after the three-hour search",
        );
        storage.close().await;
    }

    // A release title is indexer-authored: bidi and zero-width characters in it
    // would reorder or hide what the operator reads in the grab-failure warning.
    #[tokio::test]
    async fn a_grab_failure_warning_escapes_the_release_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release(
                    "r1",
                    "MARK_engine_grab_failure\u{202e}1080p",
                    100,
                )]),
            )],
        );
        strategy.record_grab_fails = true;
        let capture = crate::acquire::shared::test::capture();

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert!(
            capture.has_line_with(&[
                "acquisition could not grab the picked release",
                "library_target=fake sub [1]",
                r"MARK_engine_grab_failure\u{202e}1080p",
            ]),
            "the warning names the library target and the release, its bidi override \
             escaped; captured:\n{}",
            capture.text(),
        );
        storage.close().await;
    }

    // A search can take a minute or two, and the target can stop being wanted
    // meanwhile: unmonitored or deleted by the operator, or grabbed by hand. The
    // grab must not go ahead, and must not count as a failure the backoff damps.
    #[tokio::test]
    async fn a_target_unwanted_during_its_own_search_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
        );
        sub.unwanted_once_searched = true;
        let strategy = FakeStrategy::new(&storage, vec![sub]);

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 0,
                rejected: 1,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the target is considered and searched, then left ungrabbed",
        );
        assert!(
            strategy.grabbed.lock().unwrap().is_empty(),
            "nothing is enqueued and no grab is recorded",
        );
        assert_eq!(
            0,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "no failure is recorded, so the backoff does not damp the target",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_skips_an_unwanted_sub_without_stamping() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(vec![1], Canned::Releases(vec![release("r1", "x", 1)]));
        sub.wanted = false;
        let strategy = FakeStrategy::new(&storage, vec![sub]);
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(TickMetrics::default(), metrics);
        // Never considered → last_search_at is not stamped.
        assert_eq!(0, strategy.mark_searched_calls.load(Ordering::Relaxed));
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_pack_reserves_every_covered_child_and_singles_fall_through() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // A pack sub covering episodes 1..=3 (retain-by-matches, matched by a
        // parsed season pack), then a per-episode sub for episode 1. The pack
        // grabs; the single is a reserved-child no-op.
        let pack = FakeSub {
            covered: vec![1, 2, 3],
            item: NEVER_SEARCHED,
            wanted: true,
            unwanted_once_searched: false,
            unwanted_once_grabbed: false,
            policy: MatchPolicy::RetainByMatches,
            canned: Canned::Releases(vec![release("pack", "Show S03 1080p WEB", 100)]),
        };
        let single = blind_sub(
            vec![1],
            Canned::Releases(vec![release("e1", "Show S03E01", 90)]),
        );
        let strategy = FakeStrategy::new(&storage, vec![pack, single]);
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 2,
                grabbed: 1,
                rejected: 1,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "one pack grab; the covered single is a reserved no-op rejection"
        );
        assert_eq!(vec!["pack"], *strategy.grabbed.lock().unwrap());
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_pack_grab_rolls_back_then_its_backoff_failure_damps_the_covered_single() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let pack = FakeSub {
            covered: vec![1],
            item: NEVER_SEARCHED,
            wanted: true,
            unwanted_once_searched: false,
            unwanted_once_grabbed: false,
            policy: MatchPolicy::RetainByMatches,
            canned: Canned::Releases(vec![release("pack", "Show S03 1080p WEB", 100)]),
        };
        let single = blind_sub(
            vec![1],
            Canned::Releases(vec![release("e1", "Show S03E01", 90)]),
        );
        let mut strategy = FakeStrategy::new(&storage, vec![pack, single]);
        strategy.record_grab_fails = true;
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        // The pack's grab errors and rolls its reservation back — so the single is
        // NOT a reserved no-op (`rejected` stays 0). But the failed grab now also
        // records a backoff failure on the covered child; the single covers
        // that same child, so its backoff gate damps it this tick and it is skipped
        // rather than re-attempted. Only the pack is considered-and-errored.
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 0,
                rejected: 0,
                errored: 1,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the pack errors and records a failure; the same-child single is damped, not re-grabbed",
        );
        assert_eq!(
            1,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "exactly one backoff failure was recorded (the pack's)",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_grab_is_backed_off_and_not_re_grabbed_next_tick() {
        // A grab that fails before it records anything (e.g. NoClient
        // routing) must damp the target. The engine stamps a `Failed` streak via
        // `record_grab_failure`, so the next tick's backoff skips it instead of
        // re-searching and re-failing every tick (the hot-loop). Without the
        // `grab_sub` failure-recording call the target re-grabs on tick two (RED).
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;

        // Tick one: nothing recorded yet, so the target is considered and its grab
        // errors — and the engine records a failure for the backoff.
        let first = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(1, first.considered, "tick one considers the target");
        assert_eq!(1, first.errored, "tick one's grab errors");
        assert_eq!(
            1,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "the failed grab recorded a backoff failure",
        );

        // Tick two, a minute later: the recorded failure damps the target, so it is
        // skipped without being considered or re-grabbed.
        let second = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_060)).await;
        assert_eq!(
            TickMetrics::default(),
            second,
            "the damped target is skipped, not re-grabbed",
        );
        storage.close().await;
    }

    // A stored download-client URL the egress guard refuses is the operator's
    // to fix, and a damped target would stay un-searched long after the fix, so
    // that grab failure is not recorded for the backoff.
    #[tokio::test]
    async fn a_grab_refused_for_its_stored_client_url_is_not_backed_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;
        strategy.grab_error = || cider_import::ImportError::EgressBlocked {
            detail: "download client url host must not be a loopback or private address".to_owned(),
        };

        let first = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        let second = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_060)).await;

        assert_eq!(1, first.errored, "the refused grab counts as an error");
        assert_eq!(
            0,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "no failure is recorded for the backoff",
        );
        assert_eq!(1, second.considered, "the next tick tries the target again");
        storage.close().await;
    }

    async fn after_a_failed_grab(error: fn() -> cider_import::ImportError) -> FailedGrabRecord {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;
        strategy.grab_error = error;

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        let recorded = FailedGrabRecord {
            copy_refusals: strategy.copy_refusals.lock().unwrap().clone(),
            backoff_failures: strategy.record_grab_failure_calls.load(Ordering::Relaxed),
        };
        storage.close().await;
        recorded
    }

    #[tokio::test]
    async fn a_peer_refusing_its_copy_strikes_the_copy_and_never_damps_the_target() {
        let recorded = after_a_failed_grab(|| {
            cider_import::ImportError::from(cider_download::DownloadError::CopyRefused {
                reason: "the soulseek peer did not answer the folder listing".to_owned(),
                fault: CopyFault::Peer,
            })
        })
        .await;

        assert_eq!(
            FailedGrabRecord {
                copy_refusals: vec![
                    "the soulseek peer did not answer the folder listing".to_owned()
                ],
                backoff_failures: 0,
            },
            recorded,
        );
    }

    #[tokio::test]
    async fn a_copy_refused_for_its_content_strikes_the_copy_and_damps_the_target() {
        let refused = after_a_failed_grab(|| {
            cider_import::ImportError::from(cider_download::DownloadError::CopyRefused {
                reason: "NZBGet refused the NZB: it is empty or it is not an NZB".to_owned(),
                fault: CopyFault::Release,
            })
        })
        .await;
        let gone = after_a_failed_grab(|| cider_import::ImportError::ReleaseGone {
            detail: "torrent fetch returned status 404 Not Found".to_owned(),
        })
        .await;

        assert_eq!(
            (
                FailedGrabRecord {
                    copy_refusals: vec![
                        "NZBGet refused the NZB: it is empty or it is not an NZB".to_owned()
                    ],
                    backoff_failures: 1,
                },
                FailedGrabRecord {
                    copy_refusals: vec!["torrent fetch returned status 404 Not Found".to_owned()],
                    backoff_failures: 1,
                },
            ),
            (refused, gone),
        );
    }

    #[tokio::test]
    async fn a_setup_or_indexer_failure_never_strikes_the_copy() {
        let failures: [fn() -> cider_import::ImportError; 7] = [
            || {
                cider_import::ImportError::from(cider_download::DownloadError::Rejected {
                    reason: "NZBGet needs a username and password".to_owned(),
                })
            },
            || {
                cider_import::ImportError::from(cider_download::DownloadError::Rejected {
                    reason: "download-client URL has no host".to_owned(),
                })
            },
            || {
                cider_import::ImportError::from(cider_download::DownloadError::AuthFailed {
                    reason: "SABnzbd rejected the API key".to_owned(),
                })
            },
            || {
                cider_import::ImportError::ReleaseFetch {
                detail: "NZB fetch from http://indexer: the indexer answered error 500: Request limit reached"
                    .to_owned(),
            }
            },
            || cider_import::ImportError::ReleaseFetch {
                detail: "torrent fetch returned status 503 Service Unavailable".to_owned(),
            },
            || cider_import::ImportError::NoCapableClient {
                detail: "an .nzb release needs an enabled SABnzbd or NZBGet download client"
                    .to_owned(),
            },
            || cider_import::ImportError::InvalidReference {
                kind: "release_url",
                detail: "release download url host must not be a loopback or private address"
                    .to_owned(),
            },
        ];
        let mut refusals = Vec::new();
        for failure in failures {
            refusals.extend(after_a_failed_grab(failure).await.copy_refusals);
        }

        assert_eq!(Vec::<String>::new(), refusals);
    }

    // A release URL the egress guard refuses condemns that release, not the
    // operator's configuration: its grab failure is recorded like any unusable
    // release's, so the backoff damps the target instead of re-picking the same
    // release every tick.
    #[tokio::test]
    async fn a_grab_refused_for_its_release_url_is_backed_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;
        strategy.grab_error = || cider_import::ImportError::InvalidReference {
            kind: "release_url",
            detail: "release download url host must not be a loopback or private address"
                .to_owned(),
        };

        let first = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        let second = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_060)).await;

        assert_eq!(1, first.errored, "the refused grab counts as an error");
        assert_eq!(
            1,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "the failure is recorded for the backoff",
        );
        assert_eq!(
            TickMetrics::default(),
            second,
            "the damped target is skipped, not re-grabbed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn ranked_search_never_consults_the_wanted_predicate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(vec![1], Canned::Releases(vec![release("r1", "x", 1)]));
        sub.wanted = false; // even an unwanted sub is searched by the picker
        let strategy = FakeStrategy::new(&storage, vec![sub]);
        let ranked = run_ranked_search(&strategy, &(), at(10_000))
            .await
            .expect("ranked search")
            .releases;
        assert_eq!(
            1,
            ranked.len(),
            "the picker returns releases regardless of wanted"
        );
        assert_eq!(
            0,
            strategy.is_wanted_calls.load(Ordering::Relaxed),
            "a picker structurally cannot gate on wanted",
        );
        assert!(
            strategy.grabbed.lock().unwrap().is_empty(),
            "the picker never grabs"
        );
        let _ = storage;
    }

    #[tokio::test]
    async fn ranked_search_retains_by_match_policy_and_ranks() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Retain-by-matches sub: only a parsed season pack is kept.
        let sub = FakeSub {
            covered: vec![1],
            item: NEVER_SEARCHED,
            wanted: true,
            unwanted_once_searched: false,
            unwanted_once_grabbed: false,
            policy: MatchPolicy::RetainByMatches,
            canned: Canned::Releases(vec![
                release("single", "Show S03E01 1080p", 200), // not a pack → dropped
                release("pack", "Show S03 1080p WEB", 100),  // a pack → kept
            ]),
        };
        let strategy = FakeStrategy::new(&storage, vec![sub]);
        let ranked = run_ranked_search(&strategy, &(), at(10_000))
            .await
            .expect("ranked search")
            .releases;
        let ids: Vec<&str> = ranked.iter().map(|r| r.release_id.as_str()).collect();
        assert_eq!(vec!["pack"], ids);
        let _ = storage;
    }

    // Each sub-scope scores against its own target, so one release can come
    // back from two of them at two totals: the first copy is the one kept.
    #[tokio::test]
    async fn ranked_search_keeps_the_first_copy_of_a_release_then_ranks() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(
                    vec![1],
                    Canned::Releases(vec![release("twice", "Artist Album FLAC", 100)]),
                ),
                blind_sub(
                    vec![2],
                    Canned::Releases(vec![
                        release("twice", "Artist Album FLAC", 300),
                        release("once", "Artist Album FLAC", 200),
                    ]),
                ),
            ],
        );

        let ranked: Vec<(String, i32)> = run_ranked_search(&strategy, &(), at(10_000))
            .await
            .expect("ranked search")
            .releases
            .into_iter()
            .map(|release| (release.release_id, release.score.total))
            .collect();

        assert_eq!(
            vec![("once".to_owned(), 200), ("twice".to_owned(), 100)],
            ranked,
            "the first sub-scope's copy of `twice` is kept, then the list is ranked",
        );
        let _ = storage;
    }

    #[tokio::test]
    async fn an_already_judged_candidate_is_skipped_but_still_ranked() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let candidates = |ids: &[&str]| {
            blind_sub(
                vec![1],
                Canned::Releases(
                    ids.iter()
                        .map(|id| release(id, "Artist Album FLAC", 100))
                        .collect(),
                ),
            )
        };
        let mut next = FakeStrategy::new(&storage, vec![candidates(&["top", "next"])]);
        next.judged = vec!["top"];
        let mut none = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![7317],
                Canned::Releases(vec![release("top", "Artist Album FLAC", 100)]),
            )],
        );
        none.judged = vec!["top"];
        let capture = crate::acquire::shared::test::capture();

        let metrics = (
            run_loop(&next, SignedDuration::from_secs(1), || at(10_000)).await,
            run_loop(&none, SignedDuration::from_secs(1), || at(10_000)).await,
        );
        let ranked: Vec<String> = run_ranked_search(&next, &(), at(10_000))
            .await
            .expect("ranked search")
            .releases
            .into_iter()
            .map(|release| release.release_id)
            .collect();

        let tick = |grabbed, rejected| TickMetrics {
            considered: 1,
            grabbed,
            rejected,
            errored: 0,
            unmatched: 0,
            unreached: 0,
        };
        assert_eq!(
            (
                (tick(1, 0), tick(0, 1)),
                vec!["next".to_owned()],
                Vec::<String>::new(),
                vec!["top".to_owned(), "next".to_owned()],
            ),
            (
                metrics,
                next.grabbed.lock().unwrap().clone(),
                none.grabbed.lock().unwrap().clone(),
                ranked,
            ),
            "the judged release is skipped for the next one, a sub-scope of judged releases \
             only is rejected, and the picker lists every release",
        );
        assert!(
            capture.has_line_with(&[
                "acquisition left every acceptable candidate ungrabbed: each was already judged \
                 for this target",
                "library_target=fake sub [7317]",
            ]),
            "a sub-scope of judged releases only says so; captured:\n{}",
            capture.text(),
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_blocklisted_top_pick_is_skipped_for_the_next_candidate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: "top".to_owned(),
                title: None,
                target: None,
                reason: "retired".to_owned(),
                indexer: None,
                blocklisted_at: at(1).as_second(),
            })
            .await
            .expect("insert blocklist");
        let strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    release("top", "Show 1080p", 200),  // blocklisted → skipped
                    release("next", "Show 1080p", 100), // grabbed
                ]),
            )],
        );
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics
        );
        assert_eq!(vec!["next"], *strategy.grabbed.lock().unwrap());
        storage.close().await;
    }

    #[tokio::test]
    async fn all_candidates_blocklisted_rejects_without_grabbing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: "only".to_owned(),
                title: None,
                target: None,
                reason: "retired".to_owned(),
                indexer: None,
                blocklisted_at: at(1).as_second(),
            })
            .await
            .expect("insert blocklist");
        let strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("only", "Show 1080p", 100)]),
            )],
        );
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 0,
                rejected: 1,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics
        );
        storage.close().await;
    }

    // That the flag is also the only *consultation* is structural, not asserted here — `pick` takes no storage handle.
    #[tokio::test]
    async fn every_flagged_candidate_is_skipped_for_the_first_clean_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for release_id in ["top", "second"] {
            storage
                .blocklist()
                .insert(&NewBlocklistEntry {
                    release_id: release_id.to_owned(),
                    title: None,
                    target: None,
                    reason: "retired".to_owned(),
                    indexer: None,
                    blocklisted_at: at(1).as_second(),
                })
                .await
                .expect("insert blocklist");
        }
        let strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    release("top", "Show 1080p", 300),
                    release("second", "Show 1080p", 200),
                    release("third", "Show 1080p", 100),
                ]),
            )],
        );
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the sub-scope grabs its first unflagged candidate, no rejection",
        );
        assert_eq!(
            vec!["third"],
            *strategy.grabbed.lock().unwrap(),
            "both blocklisted candidates are skipped for the first clean one",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_failure_is_isolated_and_the_next_sub_still_grabs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let failing = blind_sub(vec![1], Canned::Fail);
        let ok = blind_sub(
            vec![2],
            Canned::Releases(vec![release("r2", "Show 1080p", 100)]),
        );
        let strategy = FakeStrategy::new(&storage, vec![failing, ok]);
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 2,
                grabbed: 1,
                rejected: 0,
                errored: 1,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the failing sub is counted; the next sub still grabs"
        );
        assert_eq!(vec!["r2"], *strategy.grabbed.lock().unwrap());
        storage.close().await;
    }

    #[tokio::test]
    async fn a_blocked_availability_gate_rejects_without_grabbing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let strategy = FakeStrategy::new(&storage, vec![blind_sub(vec![1], Canned::Blocked)]);
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 0,
                rejected: 1,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_recheck_window_skips_the_scope_without_planning() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "x", 1)]),
            )],
        );
        strategy.last_search_at = Some(at(9_999));
        // now == 10_000, min_recheck 1h → within window → skipped, never planned.
        let metrics = run_loop(&strategy, SignedDuration::from_hours(1), || at(10_000)).await;
        assert_eq!(TickMetrics::default(), metrics);
        assert_eq!(0, strategy.is_wanted_calls.load(Ordering::Relaxed));
        assert_eq!(0, strategy.mark_searched_calls.load(Ordering::Relaxed));
        storage.close().await;
    }

    // A manual search-missing over a large artist searches album after album,
    // grabbing as it goes. Its grab records must carry the moment each grab was
    // made, or a late grab reaches the reconciler already looking stalled.
    #[tokio::test]
    async fn search_missing_dates_each_grab_at_the_moment_it_happens() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(
                    vec![1],
                    Canned::Releases(vec![release("r1", "The Matrix 1999 1080p", 100)]),
                ),
                blind_sub(
                    vec![2],
                    Canned::Releases(vec![release("r2", "The Matrix Reloaded 2003 1080p", 100)]),
                ),
            ],
        );
        strategy.search_takes = SignedDuration::from_hours(3);

        let metrics = run_search_missing(
            &strategy,
            &(),
            || strategy.clock.now(),
            SEARCH_MONITORED_BUDGET,
        )
        .await
        .expect("search-missing");

        assert_eq!(2, metrics.grabbed, "both wanted children are grabbed");
        assert_eq!(
            vec![at(20_800), at(31_600)],
            *strategy.grab_times.lock().unwrap(),
            "each grab carries the moment it was recorded, not the run's start",
        );
        storage.close().await;
    }

    fn empty_subs(count: i64) -> Vec<FakeSub> {
        (1..=count)
            .map(|child| blind_sub(vec![child], Canned::Blocked))
            .collect()
    }

    // A manual search-missing runs inline behind the router's request timeout,
    // so its sub-scopes share ONE budget counted from the verb's start: each
    // search is handed what the ones before it left, and the wanted sub-scopes
    // the budget never reaches are left for the automatic loop and counted.
    #[tokio::test]
    async fn search_missing_shares_one_budget_across_its_sub_scopes() {
        const BUDGET: std::time::Duration = std::time::Duration::from_secs(25);
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut subs = empty_subs(4);
        let mut unwanted = blind_sub(vec![5], Canned::Blocked);
        unwanted.wanted = false;
        subs.push(unwanted);
        let mut strategy = FakeStrategy::new(&storage, subs);
        strategy.search_waits = std::time::Duration::from_secs(24);

        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let metrics = run_search_missing(&strategy, &(), || at(10_000), BUDGET)
            .await
            .expect("search-missing");
        let elapsed = started.elapsed();
        tokio::time::resume();

        assert_eq!(
            BUDGET, elapsed,
            "the run ends at its budget, not after four searches"
        );
        assert_eq!(
            vec![Some(BUDGET), Some(std::time::Duration::from_secs(1))],
            *strategy.deadlines.lock().unwrap(),
            "each search is handed what is left of the one budget",
        );
        assert_eq!(
            TickMetrics {
                considered: 2,
                grabbed: 0,
                rejected: 2,
                errored: 0,
                unmatched: 0,
                unreached: 2,
            },
            metrics,
            "the two wanted sub-scopes the budget never reached are counted; the unwanted one is not",
        );
        assert_eq!(
            cider_api::SearchMissingSummary {
                considered: 2,
                grabbed: 0,
                rejected: 2,
                errored: 0,
                unmatched: 0,
                unreached: 2,
            },
            metrics.into_summary(),
            "the search-missing response reports the sub-scopes left for the loop",
        );
        storage.close().await;
    }

    // The automatic loop has no budget: every due sub-scope is searched without
    // a deadline however long the searches take, and none is left unreached.
    #[tokio::test]
    async fn the_loop_searches_every_sub_scope_without_a_deadline() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(&storage, empty_subs(3));
        strategy.search_waits = std::time::Duration::from_secs(24);

        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        let elapsed = started.elapsed();
        tokio::time::resume();

        assert_eq!(
            std::time::Duration::from_secs(72),
            elapsed,
            "every search runs to its end",
        );
        assert_eq!(
            vec![None; 3],
            *strategy.deadlines.lock().unwrap(),
            "no search is handed a deadline",
        );
        assert_eq!(
            TickMetrics {
                considered: 3,
                grabbed: 0,
                rejected: 3,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "every sub-scope is searched and none is left unreached",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_grabs_wanted_children_and_ignores_the_throttle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut wanted = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
        );
        let mut unwanted = blind_sub(vec![2], Canned::Releases(vec![release("r2", "x", 1)]));
        unwanted.wanted = false;
        // A recent last_search_at would throttle the loop, and so would the
        // item's own cadence; search-missing ignores both.
        wanted.item.last_search_at = Some(at(9_999));
        let mut strategy = FakeStrategy::new(&storage, vec![wanted, unwanted]);
        strategy.last_search_at = Some(at(9_999));
        let metrics = run_search_missing(&strategy, &(), || at(10_000), SEARCH_MONITORED_BUDGET)
            .await
            .expect("search missing");
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "only the wanted child is considered, and it grabs"
        );
        assert_eq!(vec!["r1"], *strategy.grabbed.lock().unwrap());
        assert_eq!(
            (0, 0),
            (
                strategy.mark_searched_calls.load(Ordering::Relaxed),
                strategy.sub_stamps.lock().unwrap().len(),
            ),
            "search-missing never stamps last_search_at, a scope's or an item's",
        );
        storage.close().await;
    }

    // An item missing for over 30 days is searched once a day: five hours after
    // its last search its sub-scope is skipped, though its scope is due, and
    // nothing is stamped.
    #[tokio::test]
    async fn the_loop_skips_a_sub_scope_whose_items_are_not_due_on_their_cadence() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
        );
        let now = 40 * 86_400;
        sub.item.last_search_at = Some(at(now - 5 * 3_600));
        let mut strategy = FakeStrategy::new(&storage, vec![sub]);
        strategy.clock = TestClock::starting_at(now);

        let metrics = run_loop(&strategy, SignedDuration::from_hours(4), || {
            strategy.clock.now()
        })
        .await;

        assert_eq!(
            (0, 0, 0),
            (
                metrics.considered,
                strategy.mark_searched_calls.load(Ordering::Relaxed),
                strategy.sub_stamps.lock().unwrap().len(),
            ),
            "the daily item is not searched, and neither it nor its scope is stamped",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_takes_up_an_item_owed_a_retry_unless_it_is_backed_off_or_unreadable() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = 40 * 86_400;
        let mut considered = Vec::new();

        for (owes_retry, failed_before) in [
            (Some(true), false),
            (Some(true), true),
            (None, false),
            (Some(false), false),
        ] {
            let mut sub = blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            );
            sub.item.last_search_at = Some(at(now - 3_600));
            sub.item.owes_retry = owes_retry != Some(false);
            let mut strategy = FakeStrategy::new(&storage, vec![sub]);
            strategy.clock = TestClock::starting_at(now);
            strategy.last_search_at = Some(at(now - 60));
            strategy.owes_retry = owes_retry;
            if failed_before {
                strategy.failure = ConsecutiveFailures::since(1, at(now - 3_600));
            }

            let metrics = run_loop(&strategy, SignedDuration::from_hours(4), || {
                strategy.clock.now()
            })
            .await;
            considered.push(metrics.considered);
        }

        assert_eq!(
            vec![1, 0, 0, 0],
            considered,
            "only a readable retry with no earlier failure damping it beats a scope searched a minute ago",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_visit_taking_up_a_due_and_an_owed_item_marks_its_scope_scheduled_in_either_order() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let now = 40 * 86_400;
        let due = blind_sub(vec![1], Canned::Releases(Vec::new()));
        let mut owed = blind_sub(vec![2], Canned::Releases(Vec::new()));
        owed.item.last_search_at = Some(at(now - 3_600));
        owed.item.owes_retry = true;

        for subs in [[due.clone(), owed.clone()], [owed, due]] {
            let mut strategy = FakeStrategy::new(&storage, subs.to_vec());
            strategy.clock = TestClock::starting_at(now);

            let metrics = run_loop(&strategy, SignedDuration::from_hours(4), || {
                strategy.clock.now()
            })
            .await;

            assert_eq!(
                (2, vec![SearchTurn::Scheduled]),
                (metrics.considered, strategy.turns.lock().unwrap().clone()),
                "one item searched on its interval restarts the scope's, whichever came first",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_stamps_each_searched_sub_scope_when_its_search_finished() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let found = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
        );
        let empty = blind_sub(vec![2], Canned::Releases(Vec::new()));
        let mut strategy = FakeStrategy::new(&storage, vec![found, empty]);
        strategy.search_takes = SignedDuration::from_mins(10);

        run_loop(&strategy, SignedDuration::from_hours(4), || {
            strategy.clock.now()
        })
        .await;

        assert_eq!(
            vec![(vec![1], at(10_600)), (vec![2], at(11_200))],
            *strategy.sub_stamps.lock().unwrap(),
            "each sub-scope's items are stamped after its own search",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_backs_off_a_recently_failed_target() {
        // A wanted target that failed recently must NOT be re-grabbed by the
        // automatic loop until its backoff window clears. Without the backoff this
        // sub is grabbed (the bug this test pins); with it, it is skipped.
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        // One failure 1000s before now; the first-failure window is 4h, so the
        // target is still damped.
        strategy.failure = ConsecutiveFailures::since(1, at(99_000));
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(100_000)).await;
        assert_eq!(
            TickMetrics::default(),
            metrics,
            "a recently-failed target is not considered or grabbed",
        );
        assert!(
            strategy.grabbed.lock().unwrap().is_empty(),
            "the damped target is not grabbed",
        );
        // Backed off before consideration → the scope is not stamped, so it is
        // retried next tick.
        assert_eq!(0, strategy.mark_searched_calls.load(Ordering::Relaxed));
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_grabs_a_failed_target_once_the_backoff_window_passes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        // One failure 20_000s before now; the 4h (14_400s) window has passed.
        strategy.failure = ConsecutiveFailures::since(1, at(80_000));
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(100_000)).await;
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
        );
        assert_eq!(vec!["r1"], *strategy.grabbed.lock().unwrap());
        storage.close().await;
    }

    #[tokio::test]
    async fn loop_skips_a_target_whose_failure_history_read_fails() {
        // Fail-closed: a history read error must not cause a grab; the target is
        // skipped this tick and retried (no stamp), never grabbed.
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        strategy.failure_read_fails = true;
        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(100_000)).await;
        assert_eq!(TickMetrics::default(), metrics);
        assert!(strategy.grabbed.lock().unwrap().is_empty());
        assert_eq!(0, strategy.mark_searched_calls.load(Ordering::Relaxed));
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_ignores_the_failure_backoff() {
        // The manual verb bypasses the backoff (explicit operator action): it
        // never reads the failure history.
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        strategy.failure = ConsecutiveFailures::since(5, at(99_999));
        let metrics = run_search_missing(&strategy, &(), || at(100_000), SEARCH_MONITORED_BUDGET)
            .await
            .expect("search missing");
        assert_eq!(
            1, metrics.grabbed,
            "the manual verb grabs despite the backoff"
        );
        assert_eq!(vec!["r1"], *strategy.grabbed.lock().unwrap());
        assert_eq!(
            0,
            strategy.failure_history_calls.load(Ordering::Relaxed),
            "search-missing grabs without reading the failure history",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_searches_a_target_with_six_failures_once_its_backoff_passed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        strategy.failure = ConsecutiveFailures::since(6, at(99_000));

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(900_000)).await;

        assert_eq!(
            (1, vec!["r1".to_owned()]),
            (metrics.grabbed, strategy.grabbed.lock().unwrap().clone()),
            "six failures only back the target off; past the backoff it is searched again",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failure_outside_the_copy_is_recorded_for_the_backoff() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;

        let _metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(100_000)).await;

        assert_eq!(
            1,
            strategy.record_grab_failure_calls.load(Ordering::Relaxed),
            "a storage fault at the grab is recorded for the backoff like any failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn ranked_search_ignores_the_failure_backoff() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show 1080p", 100)]),
            )],
        );
        strategy.failure = ConsecutiveFailures::since(9, at(99_999));
        let ranked = run_ranked_search(&strategy, &(), at(100_000))
            .await
            .expect("ranked search")
            .releases;
        assert_eq!(
            1,
            ranked.len(),
            "the picker returns releases despite the backoff"
        );
        assert_eq!(
            0,
            strategy.failure_history_calls.load(Ordering::Relaxed),
            "the ranked picker never consults the backoff",
        );
        let _ = storage;
    }

    #[test]
    fn reservation_reserve_is_all_or_nothing() {
        let mut reservation = TickReservation::new();
        assert!(reservation.reserve(&[1, 2, 3]));
        assert!(reservation.any_reserved(&[3]));
        assert!(
            !reservation.reserve(&[3, 4]),
            "a partial overlap reserves nothing"
        );
        assert!(
            !reservation.any_reserved(&[4]),
            "4 was not reserved by the failed call"
        );
        reservation.rollback(&[1, 2, 3]);
        assert!(!reservation.any_reserved(&[1]));
    }

    // The panel's "why isn't this downloading" reads the last search outcome,
    // so every way a grabbing search can end is recorded on its target.
    #[tokio::test]
    async fn a_search_every_source_sat_out_for_a_wait_records_no_source_available() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(vec![1], Canned::Releases(Vec::new()))],
        );
        strategy.failures = IndexerFailures::from_parts(
            false,
            &[],
            &[
                ("The Pirate Bay", SourceCause::RateLimited, 20_000),
                ("RuTracker", SourceCause::Challenged, 20_000),
            ],
        );

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                vec![recorded(
                    1,
                    TargetSearchOutcome::SourcesUnavailable {
                        sources: SourceNames::new(["The Pirate Bay"]),
                    },
                )],
                (1, 0),
                1,
            ),
            (
                strategy.outcomes.lock().unwrap().clone(),
                (metrics.rejected, metrics.errored),
                strategy.sub_stamps.lock().unwrap().len(),
            ),
            "a search that asked nothing while a source waited out its rate limit names it, \
             leaves the parked one out, and is stamped on its cadence",
        );
    }

    #[tokio::test]
    async fn a_search_that_found_nothing_names_the_sources_it_missed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(vec![1], Canned::Releases(Vec::new()))],
        );
        strategy.failures = IndexerFailures::from_parts(
            true,
            &["slskd"],
            &[("The Pirate Bay", SourceCause::RateLimited, 20_000)],
        );

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![RecordedOutcome {
                missed: SourceNames::new(["The Pirate Bay", "slskd"]),
                ..recorded(1, TargetSearchOutcome::NoResults)
            }],
            *strategy.outcomes.lock().unwrap(),
            "a search an indexer answered empty while others sat out or ran out of time is \
             no_results naming those it missed",
        );
    }

    #[tokio::test]
    async fn a_search_whose_only_sources_are_parked_or_failing_found_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(vec![1], Canned::Releases(Vec::new()))],
        );
        strategy.failures = IndexerFailures::from_parts(
            false,
            &[],
            &[
                ("RuTracker", SourceCause::Challenged, 20_000),
                ("Dead", SourceCause::Unreachable, 20_000),
            ],
        );

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![recorded(1, TargetSearchOutcome::NoResults)],
            *strategy.outcomes.lock().unwrap(),
            "a source out for a challenge or a failure is no missed source, like a disabled one",
        );
    }

    #[tokio::test]
    async fn the_loop_records_how_each_search_ended() {
        let TestStorage { storage, dir: _dir } = storage().await;
        blocklist(&storage, "banned").await;
        let episode_only = FakeSub {
            policy: MatchPolicy::RetainByMatches,
            ..blind_sub(
                vec![4],
                Canned::Releases(vec![release("ep", "Show S01E01 1080p", 100)]),
            )
        };
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(vec![1], Canned::Releases(Vec::new())),
                blind_sub(vec![2], Canned::Blocked),
                blind_sub(vec![3], Canned::Fail),
                episode_only,
                blind_sub(
                    vec![5],
                    Canned::Releases(vec![release("banned", "Show S01 1080p", 100)]),
                ),
                blind_sub(
                    vec![6],
                    Canned::Releases(vec![release("seen", "Show S01 720p", 100)]),
                ),
                blind_sub(vec![7], Canned::Refused(vec!["Other Album".to_owned()])),
                blind_sub(vec![9], Canned::Unconfirmed(3)),
                blind_sub(
                    vec![8],
                    Canned::Releases(vec![
                        release("best", "Show S01 2160p", 200),
                        release("next", "Show S01 1080p", 100),
                    ]),
                ),
            ],
        );
        strategy.judged = vec!["seen"];

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![
                recorded(1, TargetSearchOutcome::NoResults),
                recorded(2, TargetSearchOutcome::AvailabilityBlocked),
                recorded(3, TargetSearchOutcome::SearchError),
                recorded(
                    4,
                    TargetSearchOutcome::AllIdentityRejected {
                        candidates: 1,
                        sample_titles: vec!["Show S01E01 1080p".to_owned()],
                    },
                ),
                recorded(5, TargetSearchOutcome::AllBlocklisted { candidates: 1 }),
                recorded(6, TargetSearchOutcome::AllJudged { candidates: 1 }),
                recorded(
                    7,
                    TargetSearchOutcome::AllIdentityRejected {
                        candidates: 1,
                        sample_titles: vec!["Other Album".to_owned()],
                    },
                ),
                recorded(9, TargetSearchOutcome::Unconfirmed { candidates: 3 }),
                recorded(
                    8,
                    TargetSearchOutcome::Grabbed {
                        candidates: 2,
                        release_title: "Show S01 2160p".to_owned(),
                    },
                ),
            ],
            *strategy.outcomes.lock().unwrap(),
            "each search is recorded once, with how it ended",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_refused_or_unconfirmed_search_is_tallied_like_an_empty_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(vec![1], Canned::Refused(vec!["Other Album".to_owned()])),
                blind_sub(vec![2], Canned::Unconfirmed(1)),
            ],
        );

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            TickMetrics {
                considered: 2,
                grabbed: 0,
                rejected: 2,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "a search whose every release the strategy refused or could not confirm rejects the target",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_grab_records_its_release_as_a_grab_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("r1", "Show S01 1080p", 100)]),
            )],
        );
        strategy.record_grab_fails = true;

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![recorded(
                1,
                TargetSearchOutcome::GrabError {
                    candidates: 1,
                    release_title: "Show S01 1080p".to_owned(),
                },
            )],
            *strategy.outcomes.lock().unwrap(),
            "the picked release is named with the failure",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_target_unwanted_mid_search_records_the_release_it_left() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut sub = blind_sub(
            vec![1],
            Canned::Releases(vec![release("r1", "Show S01 1080p", 100)]),
        );
        sub.unwanted_once_searched = true;
        let strategy = FakeStrategy::new(&storage, vec![sub]);

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![recorded(
                1,
                TargetSearchOutcome::UnwantedMidSearch {
                    candidates: 1,
                    release_title: "Show S01 1080p".to_owned(),
                },
            )],
            *strategy.outcomes.lock().unwrap(),
            "the release left ungrabbed is named",
        );
        storage.close().await;
    }

    // A season pack that grabbed reserves its episodes; their own sub-scopes
    // are not searched, so they record nothing and keep their last outcome.
    #[tokio::test]
    async fn a_sub_scope_a_pack_already_covered_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(
                    vec![1, 2],
                    Canned::Releases(vec![release("pack", "Show S01 1080p", 100)]),
                ),
                blind_sub(vec![1], Canned::Releases(Vec::new())),
            ],
        );

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![RecordedOutcome {
                covered: vec![1, 2],
                outcome: TargetSearchOutcome::Grabbed {
                    candidates: 1,
                    release_title: "Show S01 1080p".to_owned(),
                },
                missed: SourceNames::default(),
                at: at(10_000),
            }],
            *strategy.outcomes.lock().unwrap(),
            "only the pack's search is recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_outcome_is_dated_when_its_search_started() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(vec![1], Canned::Releases(Vec::new()))],
        );
        strategy.search_takes = SignedDuration::from_hours(1);

        run_loop(&strategy, SignedDuration::from_secs(1), || {
            strategy.clock.now()
        })
        .await;

        assert_eq!(
            vec![at(10_000)],
            strategy
                .outcomes
                .lock()
                .unwrap()
                .iter()
                .map(|recorded| recorded.at)
                .collect::<Vec<_>>(),
            "the outcome carries the time its search started",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_records_the_targets_its_budget_did_not_reach() {
        const BUDGET: std::time::Duration = std::time::Duration::from_secs(25);
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(&storage, empty_subs(4));
        strategy.search_waits = std::time::Duration::from_secs(24);

        tokio::time::pause();
        run_search_missing(&strategy, &(), || at(10_000), BUDGET)
            .await
            .expect("search-missing");
        tokio::time::resume();

        assert_eq!(
            vec![
                recorded(1, TargetSearchOutcome::AvailabilityBlocked),
                recorded(2, TargetSearchOutcome::AvailabilityBlocked),
                recorded(3, TargetSearchOutcome::Unreached),
                recorded(4, TargetSearchOutcome::Unreached),
            ],
            *strategy.outcomes.lock().unwrap(),
            "the searched targets record their outcome and the rest record that they were not reached",
        );
        storage.close().await;
    }

    // A store that never takes a write holds a run past its budget for the
    // unreached-record window only, not for a wait per unreached target.
    #[tokio::test]
    async fn search_missing_stops_recording_unreached_targets_at_the_window() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(&storage, empty_subs(4));
        strategy.outcome_store = OutcomeStore::Stalling;

        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let metrics = run_search_missing(&strategy, &(), || at(10_000), std::time::Duration::ZERO)
            .await
            .expect("search-missing");
        let took = started.elapsed();
        tokio::time::resume();

        assert_eq!(
            (4, 0, true),
            (
                metrics.unreached,
                metrics.considered,
                took < super::UNREACHED_RECORD_WINDOW + std::time::Duration::from_secs(1),
            ),
            "every wanted target is counted unreached, and recording them stops at the window: took {took:?}",
        );
        storage.close().await;
    }

    // Recording an outcome is best-effort and outside the tally: a store that
    // refuses every outcome leaves the tick's metrics, grabs and stamps exactly
    // as they are with a store that accepts them.
    #[tokio::test]
    async fn a_failed_outcome_write_changes_nothing_else_in_the_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let subs = vec![
            blind_sub(vec![1], Canned::Releases(Vec::new())),
            blind_sub(
                vec![2],
                Canned::Releases(vec![release("r2", "Show S01 1080p", 100)]),
            ),
            blind_sub(vec![3], Canned::Fail),
        ];
        let accepting = FakeStrategy::new(&storage, subs.clone());
        let mut refusing = FakeStrategy::new(&storage, subs);
        refusing.outcome_store = OutcomeStore::Refusing;

        let accepted = run_loop(&accepting, SignedDuration::from_secs(1), || at(10_000)).await;
        let refused = run_loop(&refusing, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 3,
                    grabbed: 1,
                    rejected: 1,
                    errored: 1,
                    unmatched: 0,
                    unreached: 0,
                },
                vec!["r2".to_owned()],
                vec![at(10_000)],
            ),
            (
                refused,
                refusing.grabbed.lock().unwrap().clone(),
                refusing.stamps.lock().unwrap().clone(),
            ),
            "the tick proceeds past every failed write",
        );
        assert_eq!(accepted, refused, "the tally does not see the writes");
        assert!(
            refusing.outcomes.lock().unwrap().is_empty(),
            "nothing was recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_usenet_candidate_with_no_usenet_client_is_skipped_for_the_torrent_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    usenet("nzb", "The Matrix 1999 2160p", 200),
                    release("magnet", "The Matrix 1999 1080p", 100),
                ]),
            )],
        );
        strategy.takes = Some(PRODUCTION_CLIENTS.to_vec());

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                vec!["magnet".to_owned()],
                vec![recorded(
                    1,
                    TargetSearchOutcome::Grabbed {
                        candidates: 2,
                        release_title: "The Matrix 1999 1080p".to_owned(),
                    },
                )],
            ),
            (
                metrics,
                strategy.grabbed.lock().unwrap().clone(),
                strategy.outcomes.lock().unwrap().clone(),
            ),
            "the higher-ranked NZB no client takes is passed over for the torrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_target_with_only_unserviceable_candidates_records_no_capable_client_and_no_failure()
    {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    usenet("nzb-1", "The Matrix 1999 2160p", 200),
                    usenet("nzb-2", "The Matrix 1999 1080p", 100),
                ]),
            )],
        );
        strategy.takes = Some(PRODUCTION_CLIENTS.to_vec());

        let first = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;
        let second = run_loop(&strategy, SignedDuration::from_secs(1), || at(20_000)).await;

        let skipped = TickMetrics {
            considered: 1,
            rejected: 1,
            ..TickMetrics::default()
        };
        let no_client = TargetSearchOutcome::NoCapableClient { candidates: 2 };
        assert_eq!(
            (
                [skipped, skipped],
                Vec::<String>::new(),
                0,
                vec![
                    recorded(1, no_client.clone()),
                    RecordedOutcome {
                        at: at(20_000),
                        ..recorded(1, no_client)
                    },
                ],
            ),
            (
                [first, second],
                strategy.grabbed.lock().unwrap().clone(),
                strategy.record_grab_failure_calls.load(Ordering::Relaxed),
                strategy.outcomes.lock().unwrap().clone(),
            ),
            "nothing is grabbed, no failure is recorded, and the next tick searches the target again",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_soulseek_folder_with_no_soulseek_client_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    soulseek("folder", "Pink Floyd - Animals FLAC", 200),
                    torrent_file("torrent", "Pink Floyd - Animals MP3", 100),
                ]),
            )],
        );
        strategy.takes = Some(vec![ReleaseUrlKind::Magnet, ReleaseUrlKind::TorrentFile]);

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    grabbed: 1,
                    ..TickMetrics::default()
                },
                vec!["torrent".to_owned()],
            ),
            (metrics, strategy.grabbed.lock().unwrap().clone()),
            "the folder no Soulseek client can take is passed over for the torrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn with_every_kind_enabled_the_pick_is_unchanged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        blocklist(&storage, "retired").await;
        let candidate_sets = [
            vec![
                unseeded("unseeded", "Show S01 2160p", 300),
                torrent_file("file", "Show S01 1080p", 200),
                soulseek("folder", "Show S01 FLAC", 100),
            ],
            vec![
                release("retired", "Show S02 2160p", 300),
                soulseek("folder-2", "Show S02 FLAC", 200),
                release("magnet-2", "Show S02 1080p", 100),
            ],
            vec![torrent_file("file-3", "Show S03 1080p", 100)],
        ];
        let subs = candidate_sets
            .iter()
            .enumerate()
            .map(|(child, releases)| {
                blind_sub(
                    vec![i64::try_from(child).expect("a small index")],
                    Canned::Releases(releases.clone()),
                )
            })
            .collect();
        let mut strategy = FakeStrategy::new(&storage, subs);
        strategy.takes = Some(PRODUCTION_CLIENTS.to_vec());

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec!["file", "folder-2", "file-3"],
            *strategy.grabbed.lock().unwrap(),
            "with a client for every transport the releases use, each target grabs what the \
             pick took before (the seeder floor and the blocklist still decide)",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_missing_skips_unserviceable_candidates_the_same_way() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![
                blind_sub(
                    vec![1],
                    Canned::Releases(vec![
                        usenet("nzb", "Show S01E01 2160p", 200),
                        release("magnet", "Show S01E01 1080p", 100),
                    ]),
                ),
                blind_sub(
                    vec![2],
                    Canned::Releases(vec![usenet("nzb-only", "Show S01E02 1080p", 100)]),
                ),
            ],
        );
        strategy.takes = Some(PRODUCTION_CLIENTS.to_vec());

        let metrics = run_search_missing(&strategy, &(), || at(10_000), SEARCH_MONITORED_BUDGET)
            .await
            .expect("search-missing runs");

        assert_eq!(
            (
                TickMetrics {
                    considered: 2,
                    grabbed: 1,
                    rejected: 1,
                    ..TickMetrics::default()
                },
                vec!["magnet".to_owned()],
                0,
                recorded(2, TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            ),
            (
                metrics,
                strategy.grabbed.lock().unwrap().clone(),
                strategy.record_grab_failure_calls.load(Ordering::Relaxed),
                strategy.outcomes.lock().unwrap()[1].clone(),
            ),
            "the manual verb passes over the NZB and records the target only NZBs could serve",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_target_whose_acceptable_releases_no_client_takes_reads_no_capable_client_before_blocklisted()
     {
        let TestStorage { storage, dir: _dir } = storage().await;
        blocklist(&storage, "retired").await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![
                    release("retired", "Show S01 1080p", 200),
                    usenet("nzb", "Show S01 720p", 100),
                ]),
            )],
        );
        strategy.takes = Some(PRODUCTION_CLIENTS.to_vec());

        run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            vec![recorded(
                1,
                TargetSearchOutcome::NoCapableClient { candidates: 2 },
            )],
            *strategy.outcomes.lock().unwrap(),
            "a client for the NZB would grab it, so the missing client is the reason recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unreadable_client_list_grabs_nothing_and_records_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut strategy = FakeStrategy::new(
            &storage,
            vec![blind_sub(
                vec![1],
                Canned::Releases(vec![release("magnet", "Show S01 1080p", 100)]),
            )],
        );
        strategy.takes = None;

        let metrics = run_loop(&strategy, SignedDuration::from_secs(1), || at(10_000)).await;

        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Vec::<String>::new(),
                0,
                Vec::<RecordedOutcome>::new(),
            ),
            (
                metrics,
                strategy.grabbed.lock().unwrap().clone(),
                strategy.record_grab_failure_calls.load(Ordering::Relaxed),
                strategy.outcomes.lock().unwrap().clone(),
            ),
            "a client list that cannot be read grabs nothing and claims no outcome (fail-closed)",
        );
        storage.close().await;
    }

    fn recorded(child: i64, outcome: TargetSearchOutcome) -> RecordedOutcome {
        RecordedOutcome {
            covered: vec![child],
            outcome,
            missed: SourceNames::default(),
            at: at(10_000),
        }
    }

    async fn blocklist(storage: &Storage, release_id: &str) {
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: release_id.to_owned(),
                title: None,
                target: None,
                reason: "retired".to_owned(),
                indexer: None,
                blocklisted_at: at(1).as_second(),
            })
            .await
            .expect("insert blocklist");
    }
}
