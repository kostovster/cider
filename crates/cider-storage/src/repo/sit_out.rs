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

    fn due_at(self, at: i64) -> Self {
        Self {
            until: at.max(self.since),
            ..self
        }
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

/// Which of an indexer's dial settings an edit changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DialEdit {
    /// Its URL or its credential.
    pub address: bool,
    /// Its timeout.
    pub timeout: bool,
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

    /// Record that an operator's edit at `at` (Unix seconds) changed `edit`'s
    /// dial settings of indexer `id`, which may make its run due at once; an
    /// edit never ends a run.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a stored run that does not decode.
    pub async fn note_edit(&self, id: i64, at: i64, edit: DialEdit) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let due = ledger_row(&mut tx, id)
            .await?
            .and_then(|row| row.sit_out)
            .filter(|run| edit_makes_due(run, edit));
        if let Some(run) = due {
            write_run(&mut tx, id, Some(&run.due_at(at))).await?;
            tx.commit().await?;
        }
        Ok(())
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

fn edit_makes_due(run: &SitOut, edit: DialEdit) -> bool {
    match run.cause() {
        SourceCause::RateLimited | SourceCause::Blocked => false,
        SourceCause::TimedOut => edit.address || edit.timeout,
        SourceCause::Challenged
        | SourceCause::AuthRefused
        | SourceCause::Unreachable
        | SourceCause::Malformed
        | SourceCause::Failed => edit.address,
    }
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::num::NonZeroU32;
    use std::time::Duration;

    use crate::error::StorageError;
    use crate::pool::contention::run_against_a_held_write_lock;
    use crate::repo::{IndexerSearchOutcome, SearchOutcomeKind};
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, storage};

    use super::{
        DialEdit, Failure, Judge, ProbeReport, ProbeVerdict, Prober, Rung, SearchDial, SitOut,
        SitOutChange, SitOutDetail, SitOutNote, SourceCause,
    };

    const NOW: i64 = 1_000_000;
    const CADENCE: i64 = 900;
    const FORM_LOGIN_HOLD: i64 = 21_600;
    const THREE_TIMEOUTS: [SearchOutcomeKind; 3] = [SearchOutcomeKind::TimedOut; 3];
    const THREE_UNREACHABLE: [SearchOutcomeKind; 3] = [SearchOutcomeKind::Unreachable; 3];

    fn rung(form_login: bool) -> Rung {
        Rung {
            now: NOW,
            cadence_secs: CADENCE,
            form_login,
        }
    }

    fn failure(cause: SourceCause, judge: Judge) -> Failure<'static> {
        Failure {
            cause,
            detail: "indexer unreachable",
            retry_after: None,
            judge,
        }
    }

    fn run_of(cause: SourceCause, strikes: u32) -> SitOut {
        SitOut::new(
            cause,
            NOW - 10,
            NOW - 10,
            NonZeroU32::new(strikes).expect("non-zero strikes"),
            SitOutDetail::new("earlier"),
            Judge::Search,
        )
        .expect("a valid run")
    }

    fn begun(failure: &Failure<'_>, form_login: bool) -> SitOut {
        SitOut::begin(failure, &rung(form_login)).expect("the run's wait fits the clock")
    }

    fn grown(run: SitOut, failure: &Failure<'_>) -> SitOut {
        run.grow(failure, &rung(false))
            .expect("the run's strikes and wait fit")
    }

    #[test]
    fn a_search_cleared_wait_doubles_from_two_minutes_to_a_two_hour_cap() {
        let waits = [1, 2, 3, 4, 5, 6, 7, 8, 40].map(|strikes| {
            grown(
                run_of(SourceCause::RateLimited, strikes),
                &failure(SourceCause::RateLimited, Judge::Search),
            )
            .until()
                - NOW
        });

        assert_eq!(
            [240, 480, 960, 1_920, 3_840, 7_200, 7_200, 7_200, 7_200],
            waits,
            "each strike doubles the wait from 2 min (the first strike) to the 2 h cap",
        );
        assert_eq!(
            120,
            begun(&failure(SourceCause::TimedOut, Judge::Search), false).until() - NOW,
            "a run's first strike waits two minutes",
        );
    }

    #[test]
    fn the_most_strikes_a_run_can_count_still_wait_the_cap() {
        let run = grown(
            run_of(SourceCause::RateLimited, u32::MAX - 1),
            &failure(SourceCause::RateLimited, Judge::Search),
        );

        assert_eq!(
            (NonZeroU32::MAX, NOW + 7_200),
            (run.strikes(), run.until()),
            "the wait stays at the cap at the most strikes a run counts, with no overflow",
        );
    }

    #[test]
    fn a_run_past_the_most_strikes_it_can_count_fails_its_write() {
        let grown = run_of(SourceCause::RateLimited, u32::MAX).grow(
            &failure(SourceCause::RateLimited, Judge::Search),
            &rung(false),
        );

        assert!(
            matches!(grown, Err(StorageError::MalformedData(_))),
            "one more strike than a run can count is a storage error, never a panic: {grown:?}",
        );
    }

    #[test]
    fn a_wait_ending_past_the_clock_s_range_fails_its_write() {
        let far = |retry_after| {
            SitOut::begin(
                &Failure {
                    retry_after: Some(retry_after),
                    ..failure(SourceCause::RateLimited, Judge::Search)
                },
                &rung(false),
            )
        };

        assert!(
            matches!(
                (
                    far(Duration::MAX),
                    far(Duration::from_secs(i64::MAX.unsigned_abs()))
                ),
                (
                    Err(StorageError::Query { .. }),
                    Err(StorageError::MalformedData(_))
                ),
            ),
            "a wait past the seconds a run stores, or ending past the clock's range, is a \
             storage error, never a panic",
        );
    }

    #[test]
    fn a_sites_retry_after_is_kept() {
        let run = begun(
            &Failure {
                retry_after: Some(Duration::from_secs(90)),
                ..failure(SourceCause::RateLimited, Judge::Search)
            },
            false,
        );

        assert_eq!(NOW + 90, run.until());
    }

    #[test]
    fn a_probe_cleared_run_is_judged_on_the_cadence_and_a_refused_form_login_after_six_hours() {
        let until =
            |cause, form_login| begun(&failure(cause, Judge::Probe), form_login).until() - NOW;

        assert_eq!(
            [CADENCE, CADENCE, 21_600, 21_600, CADENCE, CADENCE, CADENCE],
            [
                until(SourceCause::AuthRefused, false),
                until(SourceCause::Challenged, false),
                until(SourceCause::AuthRefused, true),
                until(SourceCause::Challenged, true),
                until(SourceCause::Unreachable, true),
                until(SourceCause::Malformed, true),
                until(SourceCause::Failed, false),
            ],
            "only a form login's refusal or challenge waits 6 h; every other cause waits the \
             cadence, with no ladder",
        );
        assert_eq!(
            CADENCE,
            grown(
                run_of(SourceCause::Unreachable, 30),
                &failure(SourceCause::Unreachable, Judge::Probe),
            )
            .until()
                - NOW,
            "strikes never lengthen a probe-cleared wait",
        );
    }

    #[test]
    fn a_blocked_run_waits_for_nothing() {
        let run = begun(&failure(SourceCause::Blocked, Judge::Probe), false);

        assert_eq!((NOW, NOW), (run.since(), run.until()));
    }

    #[test]
    fn a_search_failure_makes_the_search_the_judge() {
        let probed = begun(&failure(SourceCause::Unreachable, Judge::Probe), false);

        let searched = grown(
            probed.clone(),
            &failure(SourceCause::Malformed, Judge::Search),
        );
        let probed_again = grown(probed, &failure(SourceCause::Malformed, Judge::Probe));

        assert_eq!(
            (
                (Judge::Search, SourceCause::Malformed),
                (Judge::Probe, SourceCause::Malformed)
            ),
            (
                (searched.judge(), searched.cause()),
                (probed_again.judge(), probed_again.cause())
            ),
            "a grown run takes the newest cause; a search's failure makes the search its judge",
        );
    }

    #[test]
    fn a_search_cleared_run_holds_until_its_until_and_a_probe_cleared_one_always() {
        let limited = grown(
            run_of(SourceCause::RateLimited, 1),
            &failure(SourceCause::RateLimited, Judge::Search),
        );
        let refused = begun(&failure(SourceCause::AuthRefused, Judge::Probe), false);

        assert_eq!(
            ((true, false, false), (true, true, false, true)),
            (
                (
                    limited.holds(limited.until() - 1),
                    limited.holds(limited.until()),
                    limited.due(limited.until())
                ),
                (
                    refused.holds(refused.until() + 1),
                    refused.holds(NOW),
                    refused.due(refused.until() - 1),
                    refused.due(refused.until())
                )
            ),
            "a lapsed rate limit is back in the searches and never due; a refusal sits out \
             until a probe judges it, due from its until",
        );
    }

    #[test]
    fn a_detail_is_bounded_and_never_empty_or_carrying_a_query() {
        let long = "é".repeat(600);

        assert_eq!(
            (
                500,
                "no reason recorded",
                "indexer unreachable (https://tracker.example/<redacted>"
            ),
            (
                SitOutDetail::new(&long).as_str().chars().count(),
                SitOutDetail::new("").as_str(),
                SitOutDetail::new(
                    "indexer unreachable (https://tracker.example/api?apikey=s3cret)"
                )
                .as_str()
            ),
            "cut at 500 characters on a char boundary, never empty, a URL cut to its origin",
        );
    }

    #[test]
    fn a_run_ending_before_it_began_is_refused() {
        assert!(
            SitOut::new(
                SourceCause::Failed,
                10,
                9,
                NonZeroU32::MIN,
                SitOutDetail::new("x"),
                Judge::Probe
            )
            .is_err()
        );
    }

    #[test]
    fn only_a_run_begun_under_or_turned_to_another_cause_than_a_rate_limit_is_announced() {
        assert_eq!(
            [true, false, true, false, false, false, false],
            [
                SitOutChange::Began(SourceCause::TimedOut),
                SitOutChange::Began(SourceCause::RateLimited),
                SitOutChange::Grew {
                    from: SourceCause::RateLimited,
                    to: SourceCause::Unreachable
                },
                SitOutChange::Grew {
                    from: SourceCause::Unreachable,
                    to: SourceCause::Malformed
                },
                SitOutChange::Grew {
                    from: SourceCause::Unreachable,
                    to: SourceCause::RateLimited
                },
                SitOutChange::Ended,
                SitOutChange::Unchanged,
            ]
            .map(SitOutChange::announces_failure),
        );
    }

    #[test]
    fn every_cause_and_judge_round_trips_its_stored_name() {
        for cause in SourceCause::ALL {
            assert_eq!(Some(cause), SourceCause::parse(cause.as_str()));
        }
        for judge in [Judge::Search, Judge::Probe] {
            assert_eq!(Some(judge), Judge::parse(judge.as_str()));
        }
    }

    async fn ledger_indexer(storage: &Storage, auth_kind: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO indexers (name, kind, url, auth_kind, categories, enabled, priority,
                                   created_at)
             VALUES ('ledger', 'newznab', 'https://indexer.example/api', ?1, '[]', 1, 10, 1)
             RETURNING id",
        )
        .bind(auth_kind)
        .fetch_one(storage.pool().write())
        .await
        .expect("an indexer is seeded")
    }

    fn dial(id: i64, kind: SearchOutcomeKind) -> SearchDial {
        SearchDial {
            outcome: IndexerSearchOutcome {
                indexer_id: id,
                kind,
                cache: None,
                duration: Duration::from_millis(10),
            },
            reason: format!("indexer said {}", kind.as_str()),
            retry_after: None,
        }
    }

    async fn search(storage: &Storage, at: i64, id: i64, kind: SearchOutcomeKind) -> SitOutChange {
        storage
            .sit_outs()
            .note_search(at, &[dial(id, kind)])
            .await
            .expect("the search is noted")
            .pop()
            .expect("one note per dial")
            .change
    }

    async fn searches(
        storage: &Storage,
        id: i64,
        kinds: &[SearchOutcomeKind],
    ) -> Vec<SitOutChange> {
        let mut changes = Vec::new();
        for (at, kind) in (NOW..).step_by(10).zip(kinds) {
            changes.push(search(storage, at, id, *kind).await);
        }
        changes
    }

    async fn probe(
        storage: &Storage,
        id: i64,
        by: Prober,
        judge: Judge,
        verdict: ProbeVerdict,
    ) -> SitOutChange {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: id,
                probed_at: NOW + 5_000,
                by,
                judge,
                duration: Duration::from_millis(20),
                verdict,
            })
            .await
            .expect("the probe is noted")
    }

    const fn passed() -> ProbeVerdict {
        ProbeVerdict::Passed { cache: None }
    }

    fn failed(cause: SourceCause) -> ProbeVerdict {
        ProbeVerdict::Failed {
            cause,
            reason: format!("probe said {}", cause.as_str()),
        }
    }

    async fn stored_run(storage: &Storage, id: i64) -> Option<SitOut> {
        storage
            .indexer_search_outcomes()
            .streak(id)
            .await
            .expect("the run reads")
            .expect("the indexer exists")
            .sit_out
    }

    async fn checked_at(storage: &Storage, id: i64) -> Option<i64> {
        sqlx::query_scalar("SELECT last_health_check_at FROM indexers WHERE id = ?1")
            .bind(id)
            .fetch_one(storage.pool().read())
            .await
            .expect("the check time reads")
    }

    fn shape(run: &SitOut) -> (SourceCause, i64, i64, u32, Judge) {
        (
            run.cause(),
            run.since(),
            run.until(),
            run.strikes().get(),
            run.judge(),
        )
    }

    #[tokio::test]
    async fn a_rate_limit_starts_a_run_at_once_and_each_further_one_grows_its_wait() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = ledger_indexer(&storage, "none").await;

        let began = search(&storage, NOW, id, SearchOutcomeKind::RateLimited).await;
        let first = stored_run(&storage, id).await.expect("a run");
        let grew = search(&storage, NOW + 200, id, SearchOutcomeKind::RateLimited).await;
        let second = stored_run(&storage, id).await.expect("a run");

        assert_eq!(
            (
                SitOutChange::Began(SourceCause::RateLimited),
                (SourceCause::RateLimited, NOW, NOW + 120, 1, Judge::Search),
                SitOutChange::Grew {
                    from: SourceCause::RateLimited,
                    to: SourceCause::RateLimited
                },
                (
                    SourceCause::RateLimited,
                    NOW,
                    NOW + 200 + 240,
                    2,
                    Judge::Search
                ),
            ),
            (began, shape(&first), grew, shape(&second)),
            "a rate limit sits the indexer out for 2 min at once; the next doubles the wait \
             and keeps the run's start",
        );
    }

    #[tokio::test]
    async fn the_third_source_fault_failure_in_a_row_starts_a_run_and_a_cut_never_counts() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = ledger_indexer(&storage, "none").await;

        let changes = searches(
            &storage,
            id,
            &[
                SearchOutcomeKind::TimedOut,
                SearchOutcomeKind::Cut,
                SearchOutcomeKind::Unreachable,
                SearchOutcomeKind::Cut,
                SearchOutcomeKind::Malformed,
            ],
        )
        .await;
        let run = stored_run(&storage, id).await.expect("a run");

        assert_eq!(
            (
                vec![
                    SitOutChange::Unchanged,
                    SitOutChange::Unchanged,
                    SitOutChange::Unchanged,
                    SitOutChange::Unchanged,
                    SitOutChange::Began(SourceCause::Malformed),
                ],
                (
                    SourceCause::Malformed,
                    NOW + 40,
                    NOW + 40 + CADENCE,
                    1,
                    Judge::Search
                ),
                "indexer said malformed",
            ),
            (changes, shape(&run), run.detail().as_str()),
            "the third failure, recorded in the same write, starts a run under its own cause; \
             the cuts between count for nothing",
        );
    }

    #[tokio::test]
    async fn an_answered_search_ends_any_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = ledger_indexer(&storage, "none").await;
        let refused = ledger_indexer(&storage, "none").await;
        search(&storage, NOW, limited, SearchOutcomeKind::RateLimited).await;
        probe(
            &storage,
            refused,
            Prober::Loop,
            Judge::Probe,
            failed(SourceCause::AuthRefused),
        )
        .await;

        let ends = [
            search(&storage, NOW + 10, limited, SearchOutcomeKind::Answered).await,
            search(&storage, NOW + 10, refused, SearchOutcomeKind::Answered).await,
        ];

        assert_eq!(
            ([SitOutChange::Ended, SitOutChange::Ended], None, None),
            (
                ends,
                stored_run(&storage, limited).await,
                stored_run(&storage, refused).await
            ),
        );
    }

    #[tokio::test]
    async fn a_passing_loop_probe_leaves_a_rate_limited_or_timed_out_run_whole() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = ledger_indexer(&storage, "none").await;
        let slow = ledger_indexer(&storage, "none").await;
        search(&storage, NOW, limited, SearchOutcomeKind::RateLimited).await;
        search(&storage, NOW + 10, limited, SearchOutcomeKind::RateLimited).await;
        searches(&storage, slow, &THREE_TIMEOUTS).await;
        let before = (
            stored_run(&storage, limited).await,
            stored_run(&storage, slow).await,
        );

        let mut changes = Vec::new();
        for id in [limited, slow] {
            for judge in [Judge::Probe, Judge::Search] {
                changes.push(probe(&storage, id, Prober::Loop, judge, passed()).await);
            }
        }
        let after = (
            stored_run(&storage, limited).await,
            stored_run(&storage, slow).await,
        );
        let answered = search(&storage, NOW + 6_000, limited, SearchOutcomeKind::Answered).await;

        assert_eq!(
            (
                vec![SitOutChange::Unchanged; 4],
                before,
                SitOutChange::Ended
            ),
            (changes, after, answered),
            "a probe the cache answers never ends a rate limit or a run of timeouts, nor \
             resets its strikes; an answered search does",
        );
    }

    #[tokio::test]
    async fn a_loop_probe_ends_only_the_run_it_is_the_judge_of() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let challenged = ledger_indexer(&storage, "none").await;
        let unreachable = ledger_indexer(&storage, "none").await;
        probe(
            &storage,
            challenged,
            Prober::Loop,
            Judge::Probe,
            failed(SourceCause::Challenged),
        )
        .await;
        searches(&storage, unreachable, &THREE_UNREACHABLE).await;

        let changes = [
            probe(&storage, challenged, Prober::Loop, Judge::Probe, passed()).await,
            probe(&storage, unreachable, Prober::Loop, Judge::Probe, passed()).await,
            probe(&storage, unreachable, Prober::Loop, Judge::Search, passed()).await,
        ];

        assert_eq!(
            [
                SitOutChange::Ended,
                SitOutChange::Unchanged,
                SitOutChange::Ended
            ],
            changes,
            "a health probe ends the run a probe started; only a test search ends the run \
             searches started",
        );
    }

    #[tokio::test]
    async fn a_passing_test_ends_any_run() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let limited = ledger_indexer(&storage, "none").await;
        let slow = ledger_indexer(&storage, "none").await;
        let searched = ledger_indexer(&storage, "none").await;
        let probed = ledger_indexer(&storage, "none").await;
        search(&storage, NOW, limited, SearchOutcomeKind::RateLimited).await;
        searches(&storage, slow, &THREE_TIMEOUTS).await;
        searches(&storage, searched, &THREE_UNREACHABLE).await;
        probe(
            &storage,
            probed,
            Prober::Loop,
            Judge::Probe,
            failed(SourceCause::Failed),
        )
        .await;

        let mut changes = Vec::new();
        for id in [limited, slow, searched, probed] {
            changes.push(probe(&storage, id, Prober::Operator, Judge::Probe, passed()).await);
        }

        assert_eq!(vec![SitOutChange::Ended; 4], changes);
    }

    #[tokio::test]
    async fn a_run_a_probe_or_test_ended_counts_its_search_failures_anew() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let tested = ledger_indexer(&storage, "none").await;
        let judged = ledger_indexer(&storage, "none").await;
        searches(&storage, tested, &THREE_UNREACHABLE).await;
        searches(&storage, judged, &THREE_UNREACHABLE).await;
        probe(&storage, tested, Prober::Operator, Judge::Probe, passed()).await;
        probe(&storage, judged, Prober::Loop, Judge::Search, passed()).await;

        let mut after = Vec::new();
        for id in [tested, judged] {
            after.push(searches(&storage, id, &THREE_UNREACHABLE).await);
        }

        let fresh = vec![
            SitOutChange::Unchanged,
            SitOutChange::Unchanged,
            SitOutChange::Began(SourceCause::Unreachable),
        ];
        assert_eq!(
            vec![fresh.clone(), fresh],
            after,
            "after a Test or the loop's judge ends a run, one more failure starts none and \
             the third does",
        );
    }

    #[tokio::test]
    async fn a_failed_probe_starts_a_probe_judged_run_a_form_login_held_six_hours() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let form = ledger_indexer(&storage, "form_login").await;
        let cookie = ledger_indexer(&storage, "session_cookie").await;
        let at = NOW + 5_000;

        let changes = [
            probe(
                &storage,
                form,
                Prober::Loop,
                Judge::Probe,
                failed(SourceCause::Challenged),
            )
            .await,
            probe(
                &storage,
                cookie,
                Prober::Loop,
                Judge::Probe,
                failed(SourceCause::AuthRefused),
            )
            .await,
        ];

        assert_eq!(
            (
                [
                    SitOutChange::Began(SourceCause::Challenged),
                    SitOutChange::Began(SourceCause::AuthRefused)
                ],
                (
                    SourceCause::Challenged,
                    at,
                    at + FORM_LOGIN_HOLD,
                    1,
                    Judge::Probe
                ),
                (SourceCause::AuthRefused, at, at + CADENCE, 1, Judge::Probe),
            ),
            (
                changes,
                shape(&stored_run(&storage, form).await.expect("a run")),
                shape(&stored_run(&storage, cookie).await.expect("a run")),
            ),
            "a failed probe starts a run judged by the health probe: a form login waits 6 h, \
             a cookie login the cadence",
        );
    }

    #[tokio::test]
    async fn a_probe_cleared_run_waits_the_floored_cadence_of_a_row_stored_below_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query("UPDATE indexer_health_settings SET health_reprobe_secs = 1 WHERE id = 1")
            .execute(storage.pool().write())
            .await
            .expect("a sub-floor row is stored around the API");
        let id = ledger_indexer(&storage, "session_cookie").await;

        probe(
            &storage,
            id,
            Prober::Loop,
            Judge::Probe,
            failed(SourceCause::AuthRefused),
        )
        .await;

        assert_eq!(
            NOW + 5_000 + 60,
            stored_run(&storage, id).await.expect("a run").until(),
            "the run waits the 60 s re-probe floor, never the 1 s the row stores",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_probe_records_one_probe_outcome_and_when_it_ran() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = ledger_indexer(&storage, "none").await;

        probe(&storage, id, Prober::Loop, Judge::Probe, passed()).await;
        probe(
            &storage,
            id,
            Prober::Operator,
            Judge::Probe,
            failed(SourceCause::Unreachable),
        )
        .await;
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT outcome, via FROM indexer_search_outcome ORDER BY id")
                .fetch_all(storage.pool().read())
                .await
                .expect("the outcomes read");

        assert_eq!(
            (
                vec![
                    ("answered".to_owned(), "probe".to_owned()),
                    ("unreachable".to_owned(), "probe".to_owned())
                ],
                Some(NOW + 5_000)
            ),
            (rows, checked_at(&storage, id).await),
        );
    }

    #[tokio::test]
    async fn a_blocked_run_is_written_once_and_ends_once_the_url_is_allowed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.sit_outs();
        let id = ledger_indexer(&storage, "none").await;
        let reason = "indexer url host must not be a loopback or private address";

        let began = repo.note_blocked(id, NOW, reason).await.expect("blocked");
        let first = (
            stored_run(&storage, id).await,
            checked_at(&storage, id).await,
        );
        let again = repo
            .note_blocked(id, NOW + 900, reason)
            .await
            .expect("still blocked");
        let second = (
            stored_run(&storage, id).await,
            checked_at(&storage, id).await,
        );
        let ended = repo.end_blocked(id).await.expect("allowed");
        let not_blocked = repo.end_blocked(id).await.expect("nothing blocked");

        assert_eq!(
            (
                SitOutChange::Began(SourceCause::Blocked),
                (SourceCause::Blocked, NOW, NOW, 1, Judge::Probe),
                Some(NOW),
                SitOutChange::Unchanged,
                first.clone(),
                SitOutChange::Ended,
                SitOutChange::Unchanged,
                None,
            ),
            (
                began,
                shape(first.0.as_ref().expect("a run")),
                first.1,
                again,
                second,
                ended,
                not_blocked,
                stored_run(&storage, id).await,
            ),
            "a blocked row is written once and never again while blocked, so its check time \
             stays; it ends when the policy allows its URL",
        );
    }

    #[tokio::test]
    async fn an_edit_makes_a_run_due_but_never_ends_one_nor_touches_a_rate_limit() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.sit_outs();
        let limited = ledger_indexer(&storage, "none").await;
        let refused = ledger_indexer(&storage, "none").await;
        let slow = ledger_indexer(&storage, "none").await;
        search(&storage, NOW, limited, SearchOutcomeKind::RateLimited).await;
        search(&storage, NOW + 10, limited, SearchOutcomeKind::RateLimited).await;
        probe(
            &storage,
            refused,
            Prober::Loop,
            Judge::Probe,
            failed(SourceCause::AuthRefused),
        )
        .await;
        searches(&storage, slow, &THREE_TIMEOUTS).await;
        let limited_before = stored_run(&storage, limited).await;
        let refused_before = stored_run(&storage, refused).await;
        let slow_before = stored_run(&storage, slow).await;
        let at = NOW + 5_100;
        let address = DialEdit {
            address: true,
            timeout: false,
        };
        let timeout = DialEdit {
            address: false,
            timeout: true,
        };

        for id in [limited, refused, slow] {
            repo.note_edit(id, at, DialEdit::default())
                .await
                .expect("an edit of no dial setting");
        }
        let untouched = (
            stored_run(&storage, limited).await,
            stored_run(&storage, refused).await,
            stored_run(&storage, slow).await,
        );
        repo.note_edit(limited, at, address)
            .await
            .expect("an address edit of a rate-limited row");
        repo.note_edit(refused, at, timeout)
            .await
            .expect("a timeout edit of a refused row");
        let refused_after_timeout = stored_run(&storage, refused).await;
        repo.note_edit(refused, at, address)
            .await
            .expect("an address edit of a refused row");
        repo.note_edit(slow, at, timeout)
            .await
            .expect("a timeout edit of a slow row");

        assert_eq!(
            (
                (limited_before.clone(), refused_before.clone(), slow_before),
                limited_before,
                refused_before,
                Some((SourceCause::AuthRefused, NOW + 5_000, at, 1, Judge::Probe)),
                Some((SourceCause::TimedOut, NOW + 20, at, 1, Judge::Search)),
            ),
            (
                untouched,
                stored_run(&storage, limited).await,
                refused_after_timeout,
                stored_run(&storage, refused).await.as_ref().map(shape),
                stored_run(&storage, slow).await.as_ref().map(shape),
            ),
            "an edit of no dial setting, and any edit of a rate limit, leave the run as it \
             was; a new address makes a refusal due now, a new timeout a run of timeouts, and \
             neither ends the run",
        );
    }

    #[tokio::test]
    async fn the_ledger_write_waits_for_the_writer_and_asks_it_only_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = ledger_indexer(&storage, "none").await;
        searches(&storage, id, &THREE_UNREACHABLE[..2]).await;
        let repo = storage.sit_outs();

        let notes = run_against_a_held_write_lock(
            storage.pool(),
            repo.note_search(NOW + 100, &[dial(id, SearchOutcomeKind::Unreachable)]),
        )
        .await;

        assert_eq!(
            vec![SitOutNote {
                indexer_id: id,
                change: SitOutChange::Began(SourceCause::Unreachable)
            }],
            notes,
            "the write waits for a held writer, then reads its own third failure inside its \
             one transaction",
        );
    }

    #[tokio::test]
    async fn a_note_of_a_missing_indexer_changes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;

        assert_eq!(
            (SitOutChange::Unchanged, SitOutChange::Unchanged),
            (
                probe(&storage, 404, Prober::Loop, Judge::Probe, passed()).await,
                storage
                    .sit_outs()
                    .note_blocked(404, NOW, "blocked")
                    .await
                    .expect("noted"),
            ),
        );
    }

    #[tokio::test]
    async fn a_search_naming_a_missing_indexer_records_none_of_its_dials() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = ledger_indexer(&storage, "none").await;

        let noted = storage
            .sit_outs()
            .note_search(
                NOW,
                &[
                    dial(id, SearchOutcomeKind::RateLimited),
                    dial(404, SearchOutcomeKind::RateLimited),
                ],
            )
            .await;

        assert!(
            matches!(noted, Err(StorageError::Query { .. })),
            "a missing indexer fails the write: {noted:?}",
        );
        assert_eq!(
            None,
            stored_run(&storage, id).await,
            "the one transaction wrote none of the search's runs",
        );
    }
}
