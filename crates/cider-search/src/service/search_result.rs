//! What a search answers beside its releases: what it dropped, and which
//! indexers failed or sat out.

use std::collections::HashMap;

use cider_indexers::IndexerId;
use cider_storage::{IndexerRecord, SourceCause, SourceNames};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::orchestrator::{DialOutcome, DialledIndexer};
use crate::scoring::UnmatchedReason;

use super::release_view::ReleaseView;

/// One release the search saw on an indexer but dropped before it could become a
/// grab candidate, for a reason that may indicate a parser gap.
///
/// Not a wire type: it never leaves the process.
/// Healthy policy drops are never reported here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedRelease {
    /// Raw release title as the indexer reported it.
    pub title: String,
    /// Coarse, code-derived reason the release could not be classified.
    pub reason: UnmatchedReason,
}

/// What a targeted search kept, dropped and got no answer from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetedSearch {
    /// Ranked, non-disqualified releases best → worst — the grab candidates.
    pub kept: Vec<ReleaseView>,
    /// Releases dropped for a parser-gap-suspect reason (never healthy drops).
    pub unmatched: Vec<UnmatchedRelease>,
    /// How many releases the indexers returned that scoring dropped, healthy
    /// drops (a tier or language the profile refuses) included.
    pub refused: usize,
    /// The indexers that failed or timed out, and whether any indexer answered.
    pub failures: IndexerFailures,
}

/// A primary result plus the "seen but unmatched" releases observed while
/// producing it and the indexers that gave no answer.
///
/// Like [`UnmatchedRelease`], never a wire type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosed<T> {
    /// The seam's primary result.
    pub value: T,
    /// Releases dropped for a parser-gap-suspect reason (never healthy drops).
    pub unmatched: Vec<UnmatchedRelease>,
    /// The indexers that failed or timed out, and whether any indexer answered.
    pub failures: IndexerFailures,
}

impl<T> Diagnosed<T> {
    /// This result with `f` applied to its value, its unmatched releases and
    /// failures as they are.
    pub fn map<U, F>(self, f: F) -> Diagnosed<U>
    where
        F: FnOnce(T) -> U,
    {
        Diagnosed {
            value: f(self.value),
            unmatched: self.unmatched,
            failures: self.failures,
        }
    }
}

/// The indexers one or more searches got no answer from, one entry each,
/// whether any indexer those searches asked did answer, and the indexers they
/// would have asked that sat out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexerFailures {
    failed: Vec<(IndexerId, IndexerFailureView)>,
    answered: bool,
    // Dialled, and a wait or cider's own budget ended the dial: rate limited, timed out or cut.
    missed: Vec<(IndexerId, String)>,
    sat_out: Vec<(IndexerId, SatOut)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SatOut {
    name: String,
    cause: SourceCause,
    until: i64,
}

impl IndexerFailures {
    /// These failures followed by `other`'s, still one entry per indexer (its
    /// first reason kept), answered when either was.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let Self {
            failed,
            answered,
            missed,
            sat_out,
        } = other;
        let merged = failed.into_iter().fold(
            Self {
                answered: self.answered || answered,
                ..self
            },
            |failures, (indexer, failure)| failures.with(indexer, failure),
        );
        let merged = missed
            .into_iter()
            .fold(merged, |failures, (indexer, name)| {
                failures.missing(indexer, name)
            });
        sat_out
            .into_iter()
            .fold(merged, |failures, (indexer, run)| {
                failures.sitting(indexer, run)
            })
    }

    /// Whether at least one indexer was asked and none of them answered.
    #[must_use]
    pub fn every_indexer_failed(&self) -> bool {
        !self.answered && !self.failed.is_empty()
    }

    /// The sources the searches missed: ones they would have asked that sat
    /// out for a rate limit or for timeouts, then ones they asked that rate
    /// limited them, timed out or were cut short.
    #[must_use]
    pub fn missed_sources(&self) -> SourceNames {
        SourceNames::new(
            self.waiting_out()
                .chain(self.missed.iter().map(|(_, name)| name.as_str())),
        )
    }

    /// The sources that sat out for a rate limit or for timeouts, when the
    /// searches asked no source and at least one sat out so; else `None`.
    #[must_use]
    pub fn unavailable_sources(&self) -> Option<SourceNames> {
        let asked = self.answered || !self.failed.is_empty();
        let waiting = SourceNames::new(self.waiting_out());
        (!asked && !waiting.is_empty()).then_some(waiting)
    }

    /// Searches that `answered` or not, failed nowhere, missed the dialled
    /// sources `missed` and left out each of `sat_out` (its name, cause and
    /// until).
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn from_parts(
        answered: bool,
        missed: &[&str],
        sat_out: &[(&str, SourceCause, i64)],
    ) -> Self {
        let failures = missed.iter().zip(1..).fold(
            Self {
                answered,
                ..Self::default()
            },
            |failures, (name, row)| failures.missing(IndexerId::new(row), (*name).to_owned()),
        );
        sat_out.iter().zip((1..).skip(missed.len())).fold(
            failures,
            |failures, (&(name, cause, until), row)| {
                failures.sitting(
                    IndexerId::new(row),
                    SatOut {
                        name: name.to_owned(),
                        cause,
                        until,
                    },
                )
            },
        )
    }

    fn waiting_out(&self) -> impl Iterator<Item = &str> {
        self.sat_out
            .iter()
            .filter(|(_, run)| run.cause.is_search_cleared())
            .map(|(_, run)| run.name.as_str())
    }

    fn with(mut self, indexer: IndexerId, failure: IndexerFailureView) -> Self {
        if !self.failed.iter().any(|(kept, _)| *kept == indexer) {
            self.failed.push((indexer, failure));
        }
        self
    }

    fn missing(mut self, indexer: IndexerId, name: String) -> Self {
        if !self.missed.iter().any(|(kept, _)| *kept == indexer) {
            self.missed.push((indexer, name));
        }
        self
    }

    fn sitting(mut self, indexer: IndexerId, run: SatOut) -> Self {
        if !self.sat_out.iter().any(|(kept, _)| *kept == indexer) {
            self.sat_out.push((indexer, run));
        }
        self
    }

    pub(super) fn of_dials(dialled: &[DialledIndexer], names: &HashMap<IndexerId, String>) -> Self {
        let empty = Self {
            answered: dialled
                .iter()
                .any(|dialled| matches!(dialled.outcome, DialOutcome::Answered { .. })),
            ..Self::default()
        };
        dialled.iter().fold(empty, |failures, dialled| {
            let failures = match dialled.failure() {
                Some(failure) => failures.with(
                    failure.indexer,
                    indexer_failure(names, failure.indexer, failure.reason),
                ),
                None => failures,
            };
            if matches!(
                dialled.outcome,
                DialOutcome::Cut { .. }
                    | DialOutcome::TimedOut { .. }
                    | DialOutcome::RateLimited { .. }
            ) {
                failures.missing(
                    dialled.indexer,
                    super::indexer_display_name(names, dialled.indexer),
                )
            } else {
                failures
            }
        })
    }

    pub(super) fn of_runs(records: &[IndexerRecord], sitting: &[i64], now: i64) -> Self {
        records
            .iter()
            .filter(|record| sitting.contains(&record.id))
            .filter_map(|record| {
                let run = record.sit_out.as_ref().filter(|run| run.holds(now))?;
                Some((
                    IndexerId::new(record.id),
                    SatOut {
                        name: record.name.clone(),
                        cause: run.cause(),
                        until: run.until(),
                    },
                ))
            })
            .fold(Self::default(), |failures, (indexer, run)| {
                failures.sitting(indexer, run)
            })
    }
}

/// Why a source sits out the default searches, as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceCauseView {
    /// Its site is rate limiting cider.
    RateLimited,
    /// It timed out searches in a row.
    TimedOut,
    /// A bot challenge answers in its place.
    Challenged,
    /// It refuses cider's credential or login.
    AuthRefused,
    /// It cannot be reached, or answers an error status.
    Unreachable,
    /// Its answer cannot be read.
    Malformed,
    /// It fails in another way.
    Failed,
    /// The egress policy refuses its stored URL.
    Blocked,
}

impl From<SourceCause> for SourceCauseView {
    fn from(cause: SourceCause) -> Self {
        match cause {
            SourceCause::RateLimited => Self::RateLimited,
            SourceCause::TimedOut => Self::TimedOut,
            SourceCause::Challenged => Self::Challenged,
            SourceCause::AuthRefused => Self::AuthRefused,
            SourceCause::Unreachable => Self::Unreachable,
            SourceCause::Malformed => Self::Malformed,
            SourceCause::Failed => Self::Failed,
            SourceCause::Blocked => Self::Blocked,
        }
    }
}

/// One source a release search would have asked that sat out instead, so
/// the search's result lacks its releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SkippedSourceView {
    /// The source's name.
    pub indexer: String,
    /// Why it sits out.
    pub cause: SourceCauseView,
    /// Unix seconds: when a rate limit or a run of timeouts lets it back into
    /// the searches, or when cider checks it again.
    pub until: i64,
}

/// One indexer a release search got no answer from: it failed or timed out,
/// so the search's result lacks its releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct IndexerFailureView {
    /// The indexer's name.
    pub indexer: String,
    /// Why the indexer gave no answer: one line of bounded length, with any
    /// credential-bearing URL redacted.
    pub reason: String,
}

/// A release search's ranked releases and the indexers it got no answer from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct ReleaseSearchView {
    /// Ranked releases, best first.
    pub releases: Vec<ReleaseView>,
    /// The indexers that failed or timed out, one entry each; `releases` lacks
    /// what they would have returned.
    pub failures: Vec<IndexerFailureView>,
    /// The sources the search would have asked that sat out, one entry each,
    /// but a source a bot challenge parks; `releases` lacks what they would
    /// have returned.
    pub skipped: Vec<SkippedSourceView>,
}

impl ReleaseSearchView {
    /// `releases` beside the indexers `failures` names, in the order they first
    /// failed, and the sources it says sat out.
    #[must_use]
    pub fn new(releases: Vec<ReleaseView>, failures: IndexerFailures) -> Self {
        Self {
            releases,
            failures: failures
                .failed
                .into_iter()
                .map(|(_, failure)| failure)
                .collect(),
            skipped: failures
                .sat_out
                .into_iter()
                .filter(|(_, run)| !run.cause.is_parked())
                .map(|(_, run)| SkippedSourceView {
                    indexer: run.name,
                    cause: run.cause.into(),
                    until: run.until,
                })
                .collect(),
        }
    }
}

fn indexer_failure(
    names: &HashMap<IndexerId, String>,
    id: IndexerId,
    reason: &str,
) -> IndexerFailureView {
    IndexerFailureView {
        indexer: super::indexer_display_name(names, id),
        reason: cider_common::redact::log_excerpt(reason),
    }
}

#[cfg(test)]
mod tests;
