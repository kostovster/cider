//! The per-media strategy trait.
//!
//! [`MediaAcquisition`] is the small seam the shared [`engine`](super::engine)
//! pipeline drives. It supplies only what genuinely differs between movies, TV,
//! and music.

use std::fmt::{Display, Formatter};
use std::num::NonZeroUsize;
use std::ops::Add;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_core::{BetterCopy, ImdbId, QualityTier, SearchTurn, SearchedItem};
use cider_download::ReleaseUrlKind;
use cider_parser::ParsedRelease;
use cider_search::{Diagnosed, ReleaseView};
use cider_storage::{ConsecutiveFailures, SearchEnd, Storage};

/// A candidate release as the acceptance predicate sees it: the advertised
/// title, the parse derived from it, and the IMDb id the indexer tagged it
/// with.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'release> {
    /// The release title exactly as the indexer advertised it.
    pub title: &'release str,
    /// The dimensions parsed out of [`Self::title`].
    pub parsed: &'release ParsedRelease,
    /// The IMDb title the indexer tagged the release with, when it supplied
    /// one — an uploader's claim, so evidence against a film, never proof of
    /// one.
    pub imdb_id: Option<&'release ImdbId>,
}

impl<'release> Candidate<'release> {
    /// `release` as the acceptance predicate sees it, `parsed` being the parse of
    /// its title.
    pub fn of(release: &'release ReleaseView, parsed: &'release ParsedRelease) -> Self {
        Self {
            title: &release.title,
            parsed,
            imdb_id: release.imdb_id.as_ref(),
        }
    }
}

/// Whether the engine applies a sub-scope's [`MediaAcquisition::matches`]
/// predicate when filtering candidates, or trusts the strategy's search to have
/// scoped them already.
///
/// The movie loop, both TV passes and the operator
/// ranked picker post-filter through `matches`, because an indexer answers a
/// `title (year)` / `SxxEyy` / `Sxx` query with every release whose name
/// carries the searched words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchPolicy {
    /// Keep only the candidates the strategy's match predicate accepts.
    RetainByMatches,
    /// Accept the top-ranked candidate without a predicate: the strategy's
    /// search returns only releases it has established as the target (the album
    /// case, whose search checks each release's name and file list).
    TrustTargetedQuery,
}

/// What a strategy's search returned for one sub-scope.
pub enum PlanOutcome {
    /// Ranked releases (best-first) the fan-out found for this sub-scope.
    Releases(Vec<ReleaseView>),
    /// The media-specific availability gate held (a movie whose release date is
    /// not yet imminent). A rejection, never an error — nothing is grabbed and
    /// the tick moves on.
    Blocked,
    /// The search found `candidates` releases, and the strategy's own
    /// identity check refused every one by its name as not the target (the
    /// album name rule). Tallied exactly like an empty search; recorded as
    /// every release refused.
    Refused {
        /// Releases the search found.
        candidates: usize,
        /// The first refused titles, in the search's order: at most
        /// [`SAMPLE_TITLES`](cider_storage::repo::search_outcome::SAMPLE_TITLES).
        sample_titles: Vec<String>,
    },
    /// The search found `candidates` releases and some were named for the
    /// target, but none survived the check of its file list: each list did not
    /// hold the target or could not be read (unfetchable, unfinished at the
    /// deadline, refused by the egress policy, or past the check's cap).
    /// Tallied exactly like an empty search; recorded as unconfirmed.
    Unconfirmed {
        /// Releases the search found.
        candidates: usize,
    },
    /// The search found `candidates` releases and refused every one, never for
    /// naming another target: for its quality or language, for files that do
    /// not hold the target, or for files whose names other files hold.
    /// Tallied exactly like an empty search;
    /// recorded as every release refused.
    NoneAcceptable {
        /// Releases the search found.
        candidates: usize,
    },
}

impl PlanOutcome {
    /// The releases of `releases` whose tier `better` admits; every release
    /// refused when some were found and `better` admits none.
    pub fn admitted_by(better: &BetterCopy, releases: Vec<ReleaseView>) -> Self {
        let candidates = releases.len();
        let admitted: Vec<ReleaseView> = releases
            .into_iter()
            .filter(|release| is_better_copy(better, release))
            .collect();
        if admitted.is_empty() && 0 < candidates {
            Self::NoneAcceptable { candidates }
        } else {
            Self::Releases(admitted)
        }
    }
}

/// One search tick's outcome, shared across every media leg.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TickMetrics {
    /// Monitored, wanted sub-scopes examined this tick.
    pub considered: usize,
    /// Releases sent to the download client this tick.
    pub grabbed: usize,
    /// Wanted sub-scopes with no acceptable release (blocked, no result, or every
    /// ranked candidate blocklisted). A search-missing search that its budget
    /// cut short is counted here too when an indexer answered inside the budget
    /// and returned nothing acceptable: the tally does not tell it from a search
    /// that found nothing.
    pub rejected: usize,
    /// Per-sub-scope search / grab failures, a search that no indexer it asked
    /// answered included — counted, never aborting the tick.
    pub errored: usize,
    /// Releases seen on an indexer but dropped before becoming a grab candidate
    /// for a parser-gap-suspect reason. Diagnostic only.
    pub unmatched: usize,
    /// Wanted sub-scopes a search-missing run's aggregate budget ran out before
    /// reaching: not searched, left for the automatic loop. Always zero for the
    /// loop, which has no budget.
    pub unreached: usize,
}

impl Add for TickMetrics {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            considered: self.considered + other.considered,
            grabbed: self.grabbed + other.grabbed,
            rejected: self.rejected + other.rejected,
            errored: self.errored + other.errored,
            unmatched: self.unmatched + other.unmatched,
            unreached: self.unreached + other.unreached,
        }
    }
}

impl TickMetrics {
    /// Project onto the REST `SearchMissingSummary` wire type, saturating the
    /// `usize -> u32` narrowing (a tick never approaches `u32::MAX` sub-scopes).
    pub fn into_summary(self) -> cider_api::SearchMissingSummary {
        cider_api::SearchMissingSummary {
            considered: narrow(self.considered),
            grabbed: narrow(self.grabbed),
            rejected: narrow(self.rejected),
            errored: narrow(self.errored),
            unmatched: narrow(self.unmatched),
            unreached: narrow(self.unreached),
        }
    }
}

/// A grab that failed before it was recorded, and what it had left to the other
/// runs grabbing at the same moment.
#[derive(Debug)]
pub struct GrabFailure<L> {
    pub error: cider_import::ImportError,
    pub left_to_others: L,
}

impl<L> Display for GrabFailure<L> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl From<cider_import::ImportError> for GrabFailure<()> {
    fn from(error: cider_import::ImportError) -> Self {
        Self {
            error,
            left_to_others: (),
        }
    }
}

/// The per-media seam the shared acquisition engine drives. Each method supplies
/// exactly one axis of media-specific behavior; the engine owns everything else.
#[async_trait]
pub trait MediaAcquisition: Send + Sync {
    /// A library entity the loop walks (a movie, a series, an artist).
    type Scope: Send + Sync;
    /// A single unit of grabbable work within a scope, carrying the covered
    /// library-child ids the engine reserves per tick (a movie; a season pack
    /// with its episode ids; an album with its track ids; a single episode).
    type SubScope: Send + Sync;
    /// What a grab leaves to the runs already grabbing it: `()` for a media
    /// whose grab takes nothing beyond its sub-scope.
    type LeftToOthers: Send;

    /// The loop-kind tag (`movie` / `tv` / `music`) used in log fields and the
    /// shared unmatched sampler.
    fn loop_kind(&self) -> &'static str;

    /// The most sub-scopes one loop tick takes up, or `None` for no limit.
    fn tick_cap(&self) -> Option<NonZeroUsize>;

    /// Whether a search of this leg would ask any source now.
    ///
    /// # Errors
    /// [`cider_import::ImportError`] when the sources cannot be read.
    async fn asks_a_source(&self) -> Result<bool, cider_import::ImportError>;

    /// The store whose grab claims every run of this media shares.
    fn storage(&self) -> &Storage;

    /// The monitored scopes to walk this loop tick, least-recently-searched
    /// first.
    async fn scopes(&self, now: Timestamp) -> Result<Vec<Self::Scope>, cider_import::ImportError>;

    /// When the scope was last searched — the recheck-throttle input.
    fn last_search_at(&self, scope: &Self::Scope) -> Option<Timestamp>;

    /// Whether the scope holds an item owed a search at once as of `now`.
    async fn owes_retry(
        &self,
        scope: &Self::Scope,
        now: Timestamp,
    ) -> Result<bool, cider_import::ImportError>;

    /// Record that the loop searched the scope until `now`, out of turn when
    /// every sub-scope it took up was. A scheduled search stamps the scope's
    /// `last_search_at`, the loop cadence; one out of turn stamps it only for a
    /// scope that is its own one item, a movie. Called once per considered scope
    /// per tick, and not at all when it had no considered sub-scope.
    async fn mark_searched(
        &self,
        scope: &Self::Scope,
        turn: SearchTurn,
        now: Timestamp,
    ) -> Result<(), cider_import::ImportError>;

    /// The items the sub-scope searches for, with their last search and since
    /// when they have been missing as of `now`: the movie, the episode or the
    /// album, or each episode a season pack covers.
    fn searched_items(&self, sub: &Self::SubScope, now: Timestamp) -> Vec<SearchedItem>;

    /// Stamp `last_search_at` at `now` on every item the sub-scope searches
    /// for.
    async fn mark_sub_searched(
        &self,
        sub: &Self::SubScope,
        now: Timestamp,
    ) -> Result<(), cider_import::ImportError>;

    /// The ordered sub-scopes for a scope, **packs before singles**. For a movie
    /// this is a single sub-scope; for a series the pack seasons then the
    /// missing episodes; for an artist the wanted albums.
    async fn plan(
        &self,
        scope: &Self::Scope,
        now: Timestamp,
    ) -> Result<Vec<Self::SubScope>, cider_import::ImportError>;

    /// The covered library-child ids the engine reserves in the per-tick set
    /// before a grab and rolls back on grab failure (a movie's own id; every
    /// episode a season pack covers; every track of an album).
    fn covered(&self, sub: &Self::SubScope) -> Vec<i64>;

    /// A human-facing label for the sub-scope, used lazily by the unmatched
    /// sampler's log line.
    fn target_label(&self, sub: &Self::SubScope) -> String;

    /// Whether the engine applies [`Self::matches`] when picking a candidate for
    /// this sub-scope, or trusts the strategy's search.
    fn match_policy(&self, sub: &Self::SubScope) -> MatchPolicy;

    /// Whether a candidate release satisfies this sub-scope's scope. Only
    /// consulted under [`MatchPolicy::RetainByMatches`]; the trusted sub-scopes
    /// never reach it.
    fn matches(&self, sub: &Self::SubScope, candidate: Candidate<'_>) -> bool;

    /// Whether the sub-scope already holds a verdict on `release` that grabbing
    /// it again would only repeat. The grabbing verbs pass over such a release
    /// for the next candidate; the ranked picker still lists it.
    fn already_judged(&self, sub: &Self::SubScope, release: &ReleaseView) -> bool;

    /// Whether an enabled download client that builds takes a release sent as
    /// `kind`: whether this leg's grab can route one. `Err` when the clients
    /// cannot be read.
    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, cider_import::ImportError>;

    /// The durable wanted gate — file-completeness plus the open-grab
    /// no-double-grab check. Consulted by the gating verbs (the loop and manual
    /// search-missing); the ranked picker never reaches it, so a picker can
    /// never be gated on wanted.
    async fn is_wanted(
        &self,
        sub: &Self::SubScope,
        now: Timestamp,
    ) -> Result<bool, cider_import::ImportError>;

    /// The sub-scope's consecutive failures since its last successful import.
    /// `Err` when they cannot be read.
    async fn failure_history(
        &self,
        sub: &Self::SubScope,
    ) -> Result<ConsecutiveFailures, cider_import::ImportError>;

    /// Build and run the sub-scope's queries and return the ranked releases (or
    /// the availability-gate `Blocked` verdict), the unmatched diagnostics and
    /// the indexers that failed or timed out. `deadline` bounds the aggregate
    /// for the operator verbs; the loop passes `None`.
    async fn search(
        &self,
        sub: &Self::SubScope,
        deadline: Option<std::time::Duration>,
        now: Timestamp,
    ) -> Result<Diagnosed<PlanOutcome>, cider_import::ImportError>;

    /// Record a grab: the `grab_history` row with its typed target, the
    /// per-covered-child history rows and the `cider.media.grabbed.v1` event.
    /// Called after a candidate is picked and reserved; a failure rolls the
    /// reservation back. The grab runs to its end even when the caller stops
    /// awaiting it; a process shutdown mid-grab can still leave an unrecorded
    /// download or a paused pack.
    async fn record_grab(
        &self,
        sub: &Self::SubScope,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), GrabFailure<Self::LeftToOthers>>;

    /// Record a grab that failed before it was recorded as one batch of
    /// `Failed` history rows at `now`, one per covered child but those in
    /// `left_to_others`. `Err` when the rows could not be written.
    async fn record_grab_failure(
        &self,
        sub: &Self::SubScope,
        release: &ReleaseView,
        left_to_others: Self::LeftToOthers,
        now: Timestamp,
    ) -> Result<(), cider_import::ImportError>;

    /// Record that `release` was refused at its grab for `reason`, a fault of
    /// that copy, against the library title the sub-scope is for: the second
    /// refusal of one copy within 14 days blocklists it for 14 days.
    async fn record_copy_refusal(
        &self,
        sub: &Self::SubScope,
        release: &ReleaseView,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), cider_import::ImportError>;

    /// Record that a grabbing verb's search of the sub-scope, searched at `at`,
    /// ended as `end` says, on the library row whose acquisition view shows it:
    /// the movie, the episode, the season of a season pack, the album. When the
    /// row's last recorded outcome ended the same way, that outcome and its
    /// time stay as they are. `Err` when the outcome could not be recorded.
    async fn record_search_outcome(
        &self,
        sub: &Self::SubScope,
        end: &SearchEnd,
        at: Timestamp,
    ) -> Result<(), cider_import::ImportError>;
}

/// Whether `better` admits the tier `release` states.
pub fn is_better_copy(better: &BetterCopy, release: &ReleaseView) -> bool {
    QualityTier::parse(&release.quality).is_some_and(|tier| better.admits(tier))
}

// `n` as a stored count, saturating: no search returns `u32::MAX` releases, nor
// does a tick count that many sub-scopes.
pub(super) fn narrow(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
