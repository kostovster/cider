use std::num::NonZeroU32;
use std::time::Duration;

use cider_common::cadence::{self, Cadence};
use cider_common::redact;
use cider_core::AuthKind;
use sqlx::{Error as SqlxError, SqliteConnection};

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::indexer_search_outcome::{self, Via};
use crate::repo::{AnswerCache, IndexerSearchOutcome, SearchOutcomeKind};

#[cfg(feature = "crypto")]
mod edit;

#[cfg(feature = "crypto")]
pub use edit::{DialEdit, note_edit};

// The third source-fault search failure in a row starts a run.
const RUN_AFTER_FAILURES: u32 = 3;
const DETAIL_MAX_CHARS: usize = 500;
const NO_REASON: &str = "no reason recorded";
const FIRST_WAIT_SECS: i64 = 120;
const WAIT_CAP_SECS: i64 = 2 * 60 * 60;
// Six doublings of the first wait already pass the cap.
const WAIT_DOUBLINGS: u32 = 6;
// Each probe of a form login is a login POST; repeating a refused one is what keeps a tracker's block in place.
const FORM_LOGIN_HOLD_SECS: i64 = 6 * 60 * 60;

/// Why an indexer sits out the default searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceCause {
    /// Its site answered that it is rate limiting cider.
    RateLimited,
    /// It did not answer before its deadline.
    TimedOut,
    /// A bot challenge answered in its place.
    Challenged,
    /// It refused cider's credential or login.
    AuthRefused,
    /// It could not be reached, or answered an error status.
    Unreachable,
    /// Its answer could not be read.
    Malformed,
    /// It failed in any other way.
    Failed,
    /// The egress policy refuses its stored URL, so it is never dialled.
    Blocked,
}

impl SourceCause {
    const ALL: [Self; 8] = [
        Self::RateLimited,
        Self::TimedOut,
        Self::Challenged,
        Self::AuthRefused,
        Self::Unreachable,
        Self::Malformed,
        Self::Failed,
        Self::Blocked,
    ];

    /// Parse a stored cause; `None` for anything else.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cause| cause.as_str() == code)
    }

    /// The stored cause.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::TimedOut => "timed_out",
            Self::Challenged => "challenged",
            Self::AuthRefused => "auth_refused",
            Self::Unreachable => "unreachable",
            Self::Malformed => "malformed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }

    /// Whether only an answered search or an operator's Test ends a run of
    /// it, and its indexer rejoins the default searches once the run's
    /// `until` passes; a probe never ends one.
    #[must_use]
    pub const fn is_search_cleared(self) -> bool {
        matches!(self, Self::RateLimited | Self::TimedOut)
    }

    /// Whether the source is parked: shown in Settings alone, never among the
    /// sources a release search lists as skipped.
    #[must_use]
    pub const fn is_parked(self) -> bool {
        matches!(self, Self::Challenged)
    }

    /// The cause a failed search or probe outcome of `kind` stands for, or
    /// `None` for an answer or a cut.
    #[must_use]
    pub const fn of_outcome(kind: SearchOutcomeKind) -> Option<Self> {
        match kind {
            SearchOutcomeKind::Answered | SearchOutcomeKind::Cut => None,
            SearchOutcomeKind::RateLimited => Some(Self::RateLimited),
            SearchOutcomeKind::TimedOut => Some(Self::TimedOut),
            SearchOutcomeKind::Challenged => Some(Self::Challenged),
            SearchOutcomeKind::AuthRefused => Some(Self::AuthRefused),
            SearchOutcomeKind::Unreachable => Some(Self::Unreachable),
            SearchOutcomeKind::Malformed => Some(Self::Malformed),
            SearchOutcomeKind::Failed => Some(Self::Failed),
        }
    }
}

/// What readmits an indexer whose run a probe can clear: a test search, or
/// its health probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judge {
    /// Searches started the run, so only a test search ends it.
    Search,
    /// A probe started the run, so its health probe ends it.
    Probe,
}

impl Judge {
    /// Parse a stored judge; `None` for anything else.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        [Self::Search, Self::Probe]
            .into_iter()
            .find(|judge| judge.as_str() == code)
    }

    /// The stored judge.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Probe => "probe",
        }
    }
}

/// A run's reason as stored: URLs cut back to their origin, never empty, at
/// most 500 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitOutDetail(String);

impl SitOutDetail {
    /// `text` cut to what a run stores; an empty text reads "no reason
    /// recorded".
    #[must_use]
    pub fn new(text: &str) -> Self {
        let redacted = redact::redact_url_to_origin(text);
        let kept = if redacted.is_empty() {
            NO_REASON
        } else {
            redacted.as_str()
        };
        Self(kept.chars().take(DETAIL_MAX_CHARS).collect())
    }

    /// The stored text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An indexer's open run of failures: why it sits out the default searches,
/// since when, until when, and what readmits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitOut {
    cause: SourceCause,
    since: i64,
    until: i64,
    strikes: NonZeroU32,
    detail: SitOutDetail,
    judge: Judge,
}

impl SitOut {
    /// A run of `cause` from `since` to `until` (Unix seconds) after
    /// `strikes` failures.
    ///
    /// # Errors
    /// Returns [`StorageError::MalformedData`] when `until` is before
    /// `since`.
    pub fn new(
        cause: SourceCause,
        since: i64,
        until: i64,
        strikes: NonZeroU32,
        detail: SitOutDetail,
        judge: Judge,
    ) -> Result<Self, StorageError> {
        if until < since {
            return Err(StorageError::MalformedData(format!(
                "a {} run ends at {until}, before it began at {since}",
                cause.as_str()
            )));
        }
        Ok(Self {
            cause,
            since,
            until,
            strikes,
            detail,
            judge,
        })
    }

    /// Why the indexer sits out.
    #[must_use]
    pub const fn cause(&self) -> SourceCause {
        self.cause
    }

    /// When the run began, Unix seconds.
    #[must_use]
    pub const fn since(&self) -> i64 {
        self.since
    }

    /// When a search-cleared run lets its indexer rejoin the default
    /// searches, or when a probe may judge any other run next, Unix seconds.
    #[must_use]
    pub const fn until(&self) -> i64 {
        self.until
    }

    /// How many failures the run has counted.
    #[must_use]
    pub const fn strikes(&self) -> NonZeroU32 {
        self.strikes
    }

    /// The newest failure's reason.
    #[must_use]
    pub const fn detail(&self) -> &SitOutDetail {
        &self.detail
    }

    /// What readmits the indexer when a probe may clear the run.
    #[must_use]
    pub const fn judge(&self) -> Judge {
        self.judge
    }

    /// Whether the default searches leave the indexer out at `now` (Unix
    /// seconds): a search-cleared run until its `until`, any other always.
    #[must_use]
    pub const fn holds(&self, now: i64) -> bool {
        !self.cause.is_search_cleared() || now < self.until
    }

    /// Whether a probe may judge the run at `now` (Unix seconds): a run a
    /// probe can clear whose `until` has passed.
    #[must_use]
    pub const fn due(&self, now: i64) -> bool {
        !self.cause.is_search_cleared() && self.until <= now
    }

    /// Whether it leaves the indexer out at `now` (Unix seconds) for a
    /// failure: it holds and is no rate limit.
    #[must_use]
    pub const fn holds_for_a_failure(&self, now: i64) -> bool {
        !matches!(self.cause, SourceCause::RateLimited) && self.holds(now)
    }

    fn begin(failure: &Failure<'_>, rung: &Rung) -> Result<Self, StorageError> {
        let strikes = NonZeroU32::MIN;
        Self::next_until(failure, strikes, rung.now, rung).map(|until| {
            let run = Self {
                cause: failure.cause,
                since: rung.now,
                until,
                strikes,
                detail: SitOutDetail::new(failure.detail),
                judge: failure.judge,
            };
            debug_assert!(run.invariant_held());
            run
        })
    }

    fn grow(self, failure: &Failure<'_>, rung: &Rung) -> Result<Self, StorageError> {
        let strikes = self.strikes.checked_add(1).ok_or_else(|| {
            StorageError::MalformedData(format!(
                "a {} run cannot count past {} strikes",
                self.cause.as_str(),
                self.strikes
            ))
        })?;
        let judge = match failure.judge {
            Judge::Search => Judge::Search,
            Judge::Probe => self.judge,
        };
        Self::next_until(failure, strikes, self.since, rung).map(|until| {
            let run = Self {
                cause: failure.cause,
                until,
                strikes,
                detail: SitOutDetail::new(failure.detail),
                judge,
                ..self
            };
            debug_assert!(run.invariant_held());
            run
        })
    }

    fn columns(&self) -> SitOutColumns<'_> {
        SitOutColumns {
            cause: Some(self.cause.as_str()),
            since: Some(self.since),
            until: Some(self.until),
            strikes: Some(i64::from(self.strikes.get())),
            detail: Some(self.detail.as_str()),
            judge: Some(self.judge.as_str()),
        }
    }

    fn next_until(
        failure: &Failure<'_>,
        strikes: NonZeroU32,
        since: i64,
        rung: &Rung,
    ) -> Result<i64, StorageError> {
        let wait = match failure.cause {
            SourceCause::RateLimited | SourceCause::TimedOut => match failure.retry_after {
                Some(wait) => i64::try_from(wait.as_secs()).map_err(StorageError::decode)?,
                None => backoff_secs(strikes),
            },
            SourceCause::Blocked => 0,
            SourceCause::AuthRefused | SourceCause::Challenged if rung.form_login => {
                FORM_LOGIN_HOLD_SECS
            }
            SourceCause::AuthRefused
            | SourceCause::Challenged
            | SourceCause::Unreachable
            | SourceCause::Malformed
            | SourceCause::Failed => rung.cadence_secs,
        };
        match failure.cause {
            SourceCause::Blocked => Ok(since),
            _ => rung
                .now
                .checked_add(wait)
                .map(|until| until.max(since))
                .ok_or_else(|| {
                    StorageError::MalformedData(format!(
                        "a wait of {wait} s from {} ends past the clock's range",
                        rung.now
                    ))
                }),
        }
    }

    const fn invariant_held(&self) -> bool {
        self.since <= self.until
    }
}

/// How a write moved an indexer's run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SitOutChange {
    /// A run began under this cause.
    Began(SourceCause),
    /// The open run counted one more failure, now of `to`.
    Grew {
        /// The run's cause before.
        from: SourceCause,
        /// The run's cause now.
        to: SourceCause,
    },
    /// The run ended: the indexer rejoins the default searches.
    Ended,
    /// No run began, grew or ended.
    Unchanged,
}

impl SitOutChange {
    /// Whether the change announces the indexer failing: a run began under,
    /// or turned from a rate limit to, a cause other than a rate limit.
    #[must_use]
    pub const fn announces_failure(self) -> bool {
        match self {
            Self::Began(cause) => !matches!(cause, SourceCause::RateLimited),
            Self::Grew {
                from: SourceCause::RateLimited,
                to,
            } => !matches!(to, SourceCause::RateLimited),
            Self::Grew { .. } | Self::Ended | Self::Unchanged => false,
        }
    }
}

/// One dialled indexer's answer to a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchDial {
    /// How it answered.
    pub outcome: IndexerSearchOutcome,
    /// Why it failed, in its adapter's words; ignored when it answered or was
    /// cut.
    pub reason: String,
    /// The wait its site named with a rate limit.
    pub retry_after: Option<Duration>,
}

/// How one indexer's run moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SitOutNote {
    /// The `indexers` row.
    pub indexer_id: i64,
    /// How its run moved.
    pub change: SitOutChange,
}

/// Who probed an indexer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prober {
    /// The re-probe loop, which ends only a run it is the judge of.
    Loop,
    /// The operator's Test, whose pass ends any run.
    Operator,
}

/// How a probe of an indexer ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    Passed {
        /// Whether a cache answered, or `None` when the answer did not say.
        cache: Option<AnswerCache>,
    },
    /// Its site rate limited it.
    RateLimited {
        /// The adapter's words for it.
        reason: String,
        /// The wait the site named.
        retry_after: Option<Duration>,
    },
    Failed {
        cause: SourceCause,
        /// The adapter's words for it.
        reason: String,
    },
    /// cider's own limit ended it before the indexer answered: no failure,
    /// so it moves no run.
    Cut,
}

/// One probe of an indexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// The `indexers` row probed.
    pub indexer_id: i64,
    /// When it was probed, Unix seconds.
    pub probed_at: i64,
    /// Who probed it.
    pub by: Prober,
    /// What the probe was: a test search, or the health probe.
    pub judge: Judge,
    /// How long the probe took.
    pub duration: Duration,
    /// How it ended.
    pub verdict: ProbeVerdict,
}

/// The writes that move each indexer's run of failures.
pub struct SitOutRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> SitOutRepo<'pool> {
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// Record one search's `dials`, searched at `searched_at` (Unix seconds),
    /// move each dialled indexer's run, and delete its outcomes older than 30
    /// days.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, a missing indexer included,
    /// or [`StorageError::MalformedData`] on a stored run that does not
    /// decode; nothing is written then.
    pub async fn note_search(
        &self,
        searched_at: i64,
        dials: &[SearchDial],
    ) -> Result<Vec<SitOutNote>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let cadence_secs = cadence_secs(&mut tx).await?;
        let mut notes = Vec::with_capacity(dials.len());
        for dial in dials {
            let indexer_id = dial.outcome.indexer_id;
            indexer_search_outcome::record(&mut tx, searched_at, Via::Search, &dial.outcome)
                .await?;
            let change = note_dial(&mut tx, dial, searched_at, cadence_secs).await?;
            notes.push(SitOutNote { indexer_id, change });
        }
        tx.commit().await?;
        Ok(notes)
    }

    /// Record `report`'s probe and move its indexer's run; a missing row is
    /// [`SitOutChange::Unchanged`].
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a stored run that does not decode;
    /// nothing is written then.
    pub async fn note_probe(&self, report: &ProbeReport) -> Result<SitOutChange, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let change = match ledger_row(&mut tx, report.indexer_id).await? {
            Some(row) => note_probed_row(&mut tx, report, row).await?,
            None => SitOutChange::Unchanged,
        };
        tx.commit().await?;
        Ok(change)
    }

    /// Record that the egress policy refuses indexer `id`'s stored URL, at
    /// `at` (Unix seconds), for `reason`: a `blocked` run begins, or the open
    /// run turns to it. A row already blocked is not written again. A missing
    /// row is [`SitOutChange::Unchanged`].
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a stored run that does not decode.
    pub async fn note_blocked(
        &self,
        id: i64,
        at: i64,
        reason: &str,
    ) -> Result<SitOutChange, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let change = match ledger_row(&mut tx, id).await? {
            Some(row) => note_blocked_row(&mut tx, id, at, reason, row).await?,
            None => SitOutChange::Unchanged,
        };
        tx.commit().await?;
        Ok(change)
    }

    /// End indexer `id`'s `blocked` run, once the egress policy allows its
    /// stored URL; any other run, or none, is [`SitOutChange::Unchanged`].
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a stored run that does not decode.
    pub async fn end_blocked(&self, id: i64) -> Result<SitOutChange, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let blocked = ledger_row(&mut tx, id).await?.is_some_and(|row| {
            row.sit_out
                .is_some_and(|run| run.cause() == SourceCause::Blocked)
        });
        let change = if blocked {
            write_run(&mut tx, id, None).await?;
            restart_count(&mut tx, id).await?;
            SitOutChange::Ended
        } else {
            SitOutChange::Unchanged
        };
        tx.commit().await?;
        Ok(change)
    }
}

struct Failure<'detail> {
    cause: SourceCause,
    detail: &'detail str,
    retry_after: Option<Duration>,
    judge: Judge,
}

struct Rung {
    now: i64,
    cadence_secs: i64,
    form_login: bool,
}

struct SitOutColumns<'run> {
    cause: Option<&'run str>,
    since: Option<i64>,
    until: Option<i64>,
    strikes: Option<i64>,
    detail: Option<&'run str>,
    judge: Option<&'run str>,
}

impl SitOutColumns<'_> {
    const NONE: Self = Self {
        cause: None,
        since: None,
        until: None,
        strikes: None,
        detail: None,
        judge: None,
    };
}

struct LedgerRow {
    form_login: bool,
    sit_out: Option<SitOut>,
}

pub fn from_columns(
    cause: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
    strikes: Option<i64>,
    detail: Option<String>,
    judge: Option<String>,
) -> Result<Option<SitOut>, StorageError> {
    match (cause, since, until, strikes, detail, judge) {
        (None, None, None, None, None, None) => Ok(None),
        (Some(cause), Some(since), Some(until), Some(strikes), Some(detail), Some(judge)) => {
            let parsed = SourceCause::parse(&cause).ok_or_else(|| {
                StorageError::MalformedData(format!("unknown sit-out cause {cause:?}"))
            })?;
            let judge = Judge::parse(&judge).ok_or_else(|| {
                StorageError::MalformedData(format!("unknown sit-out judge {judge:?}"))
            })?;
            let strikes = u32::try_from(strikes)
                .ok()
                .and_then(NonZeroU32::new)
                .ok_or_else(|| {
                    StorageError::MalformedData(format!("a sit-out of {strikes} strikes"))
                })?;
            SitOut::new(
                parsed,
                since,
                until,
                strikes,
                SitOutDetail::new(&detail),
                judge,
            )
            .map(Some)
        }
        _ => Err(StorageError::MalformedData(
            "a sit-out with some of its columns unset".to_owned(),
        )),
    }
}

// `strikes - 1` doublings of the first wait, clamped before the shift so a long run never overflows.
fn backoff_secs(strikes: NonZeroU32) -> i64 {
    let doublings = (strikes.get() - 1).min(WAIT_DOUBLINGS);
    (FIRST_WAIT_SECS << doublings).min(WAIT_CAP_SECS)
}

async fn note_probed_row(
    conn: &mut SqliteConnection,
    report: &ProbeReport,
    row: LedgerRow,
) -> Result<SitOutChange, StorageError> {
    let (kind, cache, failure) = match &report.verdict {
        ProbeVerdict::Passed { cache } => (SearchOutcomeKind::Answered, *cache, None),
        ProbeVerdict::Cut => (SearchOutcomeKind::Cut, None, None),
        ProbeVerdict::RateLimited {
            reason,
            retry_after,
        } => (
            SearchOutcomeKind::RateLimited,
            None,
            Some(Failure {
                cause: SourceCause::RateLimited,
                detail: reason,
                retry_after: *retry_after,
                judge: Judge::Probe,
            }),
        ),
        ProbeVerdict::Failed { cause, reason } => (
            SearchOutcomeKind::of_cause(*cause),
            None,
            Some(Failure {
                cause: *cause,
                detail: reason,
                retry_after: None,
                judge: Judge::Probe,
            }),
        ),
    };
    let outcome = IndexerSearchOutcome {
        indexer_id: report.indexer_id,
        kind,
        cache,
        duration: report.duration,
    };
    indexer_search_outcome::record(&mut *conn, report.probed_at, Via::Probe, &outcome).await?;
    mark_checked(conn, report.indexer_id, report.probed_at).await?;
    let rung = Rung {
        now: report.probed_at,
        cadence_secs: cadence_secs(conn).await?,
        form_login: row.form_login,
    };
    match (failure, row.sit_out) {
        (None, Some(open)) if probe_ends(&open, report) => {
            write_run(conn, report.indexer_id, None).await?;
            restart_count(conn, report.indexer_id).await?;
            Ok(SitOutChange::Ended)
        }
        (None, _) => Ok(SitOutChange::Unchanged),
        (Some(failure), open) => {
            write_failure(conn, report.indexer_id, open, &failure, &rung).await
        }
    }
}

async fn note_blocked_row(
    conn: &mut SqliteConnection,
    id: i64,
    at: i64,
    reason: &str,
    row: LedgerRow,
) -> Result<SitOutChange, StorageError> {
    if row
        .sit_out
        .as_ref()
        .is_some_and(|run| run.cause() == SourceCause::Blocked)
    {
        Ok(SitOutChange::Unchanged)
    } else {
        let failure = Failure {
            cause: SourceCause::Blocked,
            detail: reason,
            retry_after: None,
            judge: Judge::Probe,
        };
        let rung = Rung {
            now: at,
            cadence_secs: cadence_secs(conn).await?,
            form_login: row.form_login,
        };
        mark_checked(conn, id, at).await?;
        write_failure(conn, id, row.sit_out, &failure, &rung).await
    }
}

async fn note_dial(
    conn: &mut SqliteConnection,
    dial: &SearchDial,
    searched_at: i64,
    cadence_secs: i64,
) -> Result<SitOutChange, StorageError> {
    let id = dial.outcome.indexer_id;
    let row = ledger_row(conn, id)
        .await?
        .ok_or_else(|| StorageError::from(SqlxError::RowNotFound))?;
    let rung = Rung {
        now: searched_at,
        cadence_secs,
        form_login: row.form_login,
    };
    match (SourceCause::of_outcome(dial.outcome.kind), row.sit_out) {
        (Some(cause), open) => note_failed_dial(conn, dial, cause, open, &rung).await,
        (None, Some(_)) if matches!(dial.outcome.kind, SearchOutcomeKind::Answered) => {
            write_run(conn, id, None).await?;
            Ok(SitOutChange::Ended)
        }
        (None, _) => Ok(SitOutChange::Unchanged),
    }
}

async fn note_failed_dial(
    conn: &mut SqliteConnection,
    dial: &SearchDial,
    cause: SourceCause,
    open: Option<SitOut>,
    rung: &Rung,
) -> Result<SitOutChange, StorageError> {
    let id = dial.outcome.indexer_id;
    let failure = Failure {
        cause,
        detail: &dial.reason,
        retry_after: dial.retry_after,
        judge: Judge::Search,
    };
    let moves_run = open.is_some()
        || cause == SourceCause::RateLimited
        || RUN_AFTER_FAILURES <= trailing_failures(conn, id).await?;
    if moves_run {
        write_failure(conn, id, open, &failure, rung).await
    } else {
        Ok(SitOutChange::Unchanged)
    }
}

async fn write_failure(
    conn: &mut SqliteConnection,
    id: i64,
    open: Option<SitOut>,
    failure: &Failure<'_>,
    rung: &Rung,
) -> Result<SitOutChange, StorageError> {
    let (run, change) = match open {
        None => (
            SitOut::begin(failure, rung)?,
            SitOutChange::Began(failure.cause),
        ),
        Some(open) => {
            let from = open.cause();
            let run = open.grow(failure, rung)?;
            let to = run.cause();
            (run, SitOutChange::Grew { from, to })
        }
    };
    write_run(conn, id, Some(&run)).await?;
    Ok(change)
}

fn probe_ends(run: &SitOut, report: &ProbeReport) -> bool {
    let judged = match report.by {
        Prober::Operator => true,
        Prober::Loop => !run.cause().is_search_cleared() && run.judge() == report.judge,
    };
    judged && matches!(report.verdict, ProbeVerdict::Passed { .. })
}

async fn ledger_row(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<Option<LedgerRow>, StorageError> {
    let row = sqlx::query!(
        r#"SELECT auth_kind,
                  sit_out_cause AS "sit_out_cause?: String",
                  sit_out_since AS "sit_out_since?: i64",
                  sit_out_until AS "sit_out_until?: i64",
                  sit_out_strikes AS "sit_out_strikes?: i64",
                  sit_out_detail AS "sit_out_detail?: String",
                  sit_out_judge AS "sit_out_judge?: String"
             FROM indexers WHERE id = ?1"#,
        id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| {
        from_columns(
            row.sit_out_cause,
            row.sit_out_since,
            row.sit_out_until,
            row.sit_out_strikes,
            row.sit_out_detail,
            row.sit_out_judge,
        )
        .map(|sit_out| LedgerRow {
            form_login: AuthKind::parse(&row.auth_kind) == Some(AuthKind::FormLogin),
            sit_out,
        })
    })
    .transpose()
}

async fn write_run(
    conn: &mut SqliteConnection,
    id: i64,
    run: Option<&SitOut>,
) -> Result<(), StorageError> {
    let columns = run.map_or(SitOutColumns::NONE, SitOut::columns);
    sqlx::query!(
        "UPDATE indexers
            SET sit_out_cause = ?2, sit_out_since = ?3, sit_out_until = ?4,
                sit_out_strikes = ?5, sit_out_detail = ?6, sit_out_judge = ?7
          WHERE id = ?1",
        id,
        columns.cause,
        columns.since,
        columns.until,
        columns.strikes,
        columns.detail,
        columns.judge,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// A probe or a Test that ends a run starts the count of search failures anew.
async fn restart_count(conn: &mut SqliteConnection, id: i64) -> Result<(), StorageError> {
    sqlx::query!(
        "UPDATE indexers
            SET failures_counted_after =
                (SELECT MAX(id) FROM indexer_search_outcome WHERE indexer_id = ?1)
          WHERE id = ?1",
        id,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn mark_checked(conn: &mut SqliteConnection, id: i64, at: i64) -> Result<(), StorageError> {
    sqlx::query!(
        "UPDATE indexers SET last_health_check_at = ?2 WHERE id = ?1",
        id,
        at,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn cadence_secs(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    sqlx::query_scalar!("SELECT health_reprobe_secs FROM indexer_health_settings WHERE id = 1")
        .fetch_one(&mut *conn)
        .await
        .map(|stored| Cadence::from_row(stored, cadence::HEALTH_REPROBE).secs())
        .map_err(StorageError::from)
}

// The streak read every reader takes, on the write's own connection, so this search's outcome counts.
async fn trailing_failures(conn: &mut SqliteConnection, id: i64) -> Result<u32, StorageError> {
    Ok(indexer_search_outcome::read_streaks(&mut *conn, Some(id))
        .await?
        .pop()
        .and_then(|streak| streak.streak)
        .map_or(0, |streak| streak.count.get()))
}

#[cfg(test)]
mod test;
