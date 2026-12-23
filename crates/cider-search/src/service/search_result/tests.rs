use std::collections::HashMap;
use std::time::Duration;

use cider_storage::{SourceCause, SourceNames};

use crate::fixtures::failure;
use crate::orchestrator::{DialOutcome, DialledIndexer};

use super::{IndexerFailures, ReleaseSearchView};

#[test]
fn merged_failures_keep_one_entry_per_indexer_and_any_answer() {
    let id = cider_indexers::IndexerId::new;
    let album = IndexerFailures {
        failed: vec![(id(1), failure("tpb", "deadline has elapsed"))],
        answered: false,
        ..IndexerFailures::default()
    };
    let fallback = IndexerFailures {
        failed: vec![
            (id(1), failure("tpb", "HTTP 500")),
            (id(2), failure("rutracker", "login wall")),
        ],
        answered: true,
        ..IndexerFailures::default()
    };

    let merged = album.merge(fallback);

    assert_eq!(
        (
            false,
            vec![
                failure("tpb", "deadline has elapsed"),
                failure("rutracker", "login wall"),
            ],
        ),
        (
            merged.every_indexer_failed(),
            ReleaseSearchView::new(Vec::new(), merged).failures,
        ),
        "an indexer keeps its first reason, and an answer in either search counts",
    );
}

fn dialled(indexer: i64, outcome: DialOutcome) -> DialledIndexer {
    DialledIndexer {
        indexer: cider_indexers::IndexerId::new(indexer),
        outcome,
        elapsed: Duration::from_secs(1),
    }
}

fn sat_out(indexer: i64, name: &str, cause: SourceCause) -> IndexerFailures {
    IndexerFailures::default().sitting(
        cider_indexers::IndexerId::new(indexer),
        super::SatOut {
            name: name.to_owned(),
            cause,
            until: 1_000,
        },
    )
}

#[test]
fn a_dial_a_wait_or_the_budget_ended_is_missed_and_a_failing_one_is_not() {
    let names: HashMap<cider_indexers::IndexerId, String> = [
        (1, "Answering"),
        (2, "Rate Limiting"),
        (3, "Slow"),
        (4, "Cut Short"),
        (5, "Refusing"),
        (6, "Broken"),
    ]
    .into_iter()
    .map(|(id, name)| (cider_indexers::IndexerId::new(id), name.to_owned()))
    .collect();
    let reason = |text: &str| text.to_owned();
    let failures = IndexerFailures::of_dials(
        &[
            dialled(1, DialOutcome::Answered { cache: None }),
            dialled(
                2,
                DialOutcome::RateLimited {
                    reason: reason("HTTP 429"),
                    retry_after: None,
                },
            ),
            dialled(
                3,
                DialOutcome::TimedOut {
                    reason: reason("deadline has elapsed"),
                },
            ),
            dialled(
                4,
                DialOutcome::Cut {
                    reason: reason("budget spent"),
                },
            ),
            dialled(
                5,
                DialOutcome::Failed {
                    reason: reason("login refused"),
                    cause: SourceCause::AuthRefused,
                },
            ),
            dialled(
                6,
                DialOutcome::Failed {
                    reason: reason("HTTP 500"),
                    cause: SourceCause::Failed,
                },
            ),
        ],
        &names,
    );

    assert_eq!(
        (
            SourceNames::new(["Rate Limiting", "Slow", "Cut Short"]),
            None,
            5,
        ),
        (
            failures.missed_sources(),
            failures.unavailable_sources(),
            ReleaseSearchView::new(Vec::new(), failures).failures.len(),
        ),
        "a rate limited, timed-out or cut dial is missed; a refused or failed one is a \
             failure only, and a search that asked sources has some available",
    );
}

#[test]
fn only_a_source_waiting_out_a_rate_limit_or_timeouts_is_missed_or_unavailable() {
    let waiting = sat_out(1, "The Pirate Bay", SourceCause::RateLimited)
        .merge(sat_out(2, "Slow", SourceCause::TimedOut))
        .merge(sat_out(3, "RuTracker", SourceCause::Challenged))
        .merge(sat_out(4, "Dead", SourceCause::Unreachable));
    let parked_only = sat_out(3, "RuTracker", SourceCause::Challenged);
    let asked = waiting.clone().merge(IndexerFailures {
        answered: true,
        ..IndexerFailures::default()
    });

    assert_eq!(
        (
            SourceNames::new(["The Pirate Bay", "Slow"]),
            Some(SourceNames::new(["The Pirate Bay", "Slow"])),
            (SourceNames::default(), None),
            None,
        ),
        (
            waiting.missed_sources(),
            waiting.unavailable_sources(),
            (
                parked_only.missed_sources(),
                parked_only.unavailable_sources()
            ),
            asked.unavailable_sources(),
        ),
        "a rate limit or a run of timeouts is missed, and with no source asked leaves no \
             source available; a challenge or an unreachable source is neither, like a \
             disabled one",
    );
}
