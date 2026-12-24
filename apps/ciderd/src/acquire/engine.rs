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
use super::strategy::{
    self, Candidate, GrabFailure, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
};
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

// Why a candidate is passed over, furthest from a grab first: of a search that
// grabs nothing, the greatest reason among its candidates is the one recorded.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PassedOver {
    NotTheTarget,
    Blocklisted,
    Judged,
    // Last, because adding or fixing a client is what lets the target grab.
    NoCapableClient,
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
    let why_passed_over =
        |release: &ReleaseView| passed_over(strategy, sub, policy, &unserviceable, release);
    // The blocklist verdict rides in on the search's `blocklisted` flag, so
    // a blocklist read failure is already an errored search above — never a pick
    // failure here.
    let Some(release) = pick(&releases, |release| why_passed_over(release).is_none()) else {
        let reason = releases
            .iter()
            .filter_map(why_passed_over)
            .max()
            .unwrap_or(PassedOver::NotTheTarget);
        log_empty_pick(strategy, sub, releases.len(), reason);
        let outcome = match reason {
            PassedOver::NoCapableClient => TargetSearchOutcome::NoCapableClient { candidates },
            PassedOver::Judged => TargetSearchOutcome::AllJudged { candidates },
            PassedOver::Blocklisted => TargetSearchOutcome::AllBlocklisted { candidates },
            PassedOver::NotTheTarget => TargetSearchOutcome::AllIdentityRejected {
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
        Err(GrabFailure {
            error: err,
            left_to_others,
        }) => {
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
                && let Err(record_err) = strategy
                    .record_grab_failure(sub, release, left_to_others, clock())
                    .await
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
    candidates: usize,
    reason: PassedOver,
) {
    match reason {
        PassedOver::NoCapableClient => tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates,
            "acquisition left every acceptable candidate ungrabbed: no enabled download client that builds takes the transport it is sent over",
        ),
        PassedOver::Judged => tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates,
            "acquisition left every acceptable candidate ungrabbed: each was already judged for this target",
        ),
        PassedOver::Blocklisted => tracing::debug!(
            loop_kind = strategy.loop_kind(),
            candidates,
            "acquisition found every acceptable candidate blocklisted",
        ),
        // A match predicate too strict looks exactly like "the trackers
        // published nothing" without this line, which is how a
        // rejected-everything movie loop reads as a quiet miss.
        PassedOver::NotTheTarget => tracing::info!(
            loop_kind = strategy.loop_kind(),
            library_target = %strategy.target_label(sub),
            candidates,
            "acquisition rejected every candidate as not the wanted release",
        ),
    }
}

fn passed_over<S: MediaAcquisition>(
    strategy: &S,
    sub: &S::SubScope,
    policy: MatchPolicy,
    unserviceable: &Unserviceable,
    release: &ReleaseView,
) -> Option<PassedOver> {
    if !accepts(strategy, sub, policy, release) {
        Some(PassedOver::NotTheTarget)
    } else if release.blocklisted() {
        Some(PassedOver::Blocklisted)
    } else if strategy.already_judged(sub, release) {
        Some(PassedOver::Judged)
    } else if unserviceable.refuses(release) {
        Some(PassedOver::NoCapableClient)
    } else {
        None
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
mod test;
