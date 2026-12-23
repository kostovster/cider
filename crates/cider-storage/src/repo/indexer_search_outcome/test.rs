#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;
use std::time::Duration;

use tempfile::TempDir;

use crate::storage::Storage;
use crate::test_util::{TestStorage, storage};

use super::{
    AnswerCache, IndexerSearchOutcome, SEARCH_OUTCOME_RETENTION_SECS, SearchOutcomeKind,
    SourceCause, Via,
};

#[test]
fn a_failure_cause_records_the_outcome_of_its_own_name() {
    let causes = [
        SourceCause::RateLimited,
        SourceCause::TimedOut,
        SourceCause::Challenged,
        SourceCause::AuthRefused,
        SourceCause::Unreachable,
        SourceCause::Malformed,
        SourceCause::Failed,
    ];

    assert_eq!(
        causes.map(|cause| (cause.as_str(), Some(cause))),
        causes.map(|cause| {
            let kind = SearchOutcomeKind::of_cause(cause);
            (kind.as_str(), SourceCause::of_outcome(kind))
        }),
    );
}

async fn storage_with_two_indexers() -> (Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (1, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (2, 'RuTracker', 'rutracker', 'https://rutracker.org/',
                     '[\"2040\"]', 1, 20, 2)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the indexers are seeded");
    (storage, dir)
}

async fn stored(storage: &Storage) -> Vec<(i64, i64, String, i64)> {
    sqlx::query_as(
        "SELECT indexer_id, searched_at, outcome, duration_ms
               FROM indexer_search_outcome ORDER BY id",
    )
    .fetch_all(storage.pool().read())
    .await
    .expect("the outcomes read")
}

fn outcome(indexer_id: i64, kind: SearchOutcomeKind, millis: u64) -> IndexerSearchOutcome {
    IndexerSearchOutcome {
        indexer_id,
        kind,
        cache: None,
        duration: Duration::from_millis(millis),
    }
}

async fn record_via(storage: &Storage, at: i64, via: Via, outcomes: &[IndexerSearchOutcome]) {
    let mut conn = storage.pool().write().acquire().await.expect("the writer");
    for outcome in outcomes {
        super::record(&mut conn, at, via, outcome)
            .await
            .expect("an outcome is recorded");
    }
}

async fn record(storage: &Storage, at: i64, outcomes: &[IndexerSearchOutcome]) {
    record_via(storage, at, Via::Search, outcomes).await;
}

#[tokio::test]
async fn each_outcome_kind_is_stored_by_its_origin_with_its_cache_status() {
    let (storage, _dir) = storage_with_two_indexers().await;
    let kinds = [
        SearchOutcomeKind::Answered,
        SearchOutcomeKind::Cut,
        SearchOutcomeKind::RateLimited,
        SearchOutcomeKind::TimedOut,
        SearchOutcomeKind::Challenged,
        SearchOutcomeKind::AuthRefused,
        SearchOutcomeKind::Unreachable,
        SearchOutcomeKind::Malformed,
        SearchOutcomeKind::Failed,
    ];
    let mut outcomes = kinds
        .iter()
        .map(|kind| outcome(1, *kind, 10))
        .collect::<Vec<_>>();
    outcomes.push(IndexerSearchOutcome {
        cache: Some(AnswerCache::Hit),
        ..outcome(2, SearchOutcomeKind::Answered, 10)
    });
    outcomes.push(IndexerSearchOutcome {
        cache: Some(AnswerCache::Miss),
        ..outcome(2, SearchOutcomeKind::Answered, 10)
    });

    record(&storage, 1_000, &outcomes).await;
    record_via(
        &storage,
        1_000,
        Via::Probe,
        &[outcome(2, SearchOutcomeKind::Answered, 10)],
    )
    .await;
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT outcome, via, cache FROM indexer_search_outcome ORDER BY id")
            .fetch_all(storage.pool().read())
            .await
            .expect("the outcomes read");

    let row = |kind: &str, via: &str, cache: Option<&str>| {
        (kind.to_owned(), via.to_owned(), cache.map(str::to_owned))
    };
    assert_eq!(
        vec![
            row("answered", "search", None),
            row("cut", "search", None),
            row("rate_limited", "search", None),
            row("timed_out", "search", None),
            row("challenged", "search", None),
            row("auth_refused", "search", None),
            row("unreachable", "search", None),
            row("malformed", "search", None),
            row("failed", "search", None),
            row("answered", "search", Some("hit")),
            row("answered", "search", Some("miss")),
            row("answered", "probe", None),
        ],
        rows,
        "every kind is stored by its name and its origin, with the cache status its answer \
             carried",
    );
}

#[tokio::test]
async fn a_streak_counts_every_typed_failure_and_never_a_cut() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, kind) in [
        (100, SearchOutcomeKind::Answered),
        (200, SearchOutcomeKind::Challenged),
        (300, SearchOutcomeKind::Cut),
        (400, SearchOutcomeKind::AuthRefused),
        (500, SearchOutcomeKind::Unreachable),
        (600, SearchOutcomeKind::Cut),
        (700, SearchOutcomeKind::Malformed),
    ] {
        record(&storage, at, &[outcome(1, kind, 10)]).await;
    }

    let read = storage
        .indexer_search_outcomes()
        .streak(1)
        .await
        .expect("streak")
        .expect("indexer 1");

    assert_eq!(
        Some(streak(4, 200)),
        read.streak,
        "a challenge, a refused login, an unreachable host and an unreadable answer are \
             failed searches; a cut search neither counts nor ends the streak",
    );
}

#[tokio::test]
async fn cut_searches_never_break_a_run_of_timeouts() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, first, second) in [
        (100, SearchOutcomeKind::Cut, SearchOutcomeKind::TimedOut),
        (200, SearchOutcomeKind::Cut, SearchOutcomeKind::Cut),
        (300, SearchOutcomeKind::Cut, SearchOutcomeKind::TimedOut),
        (400, SearchOutcomeKind::Cut, SearchOutcomeKind::Cut),
        (500, SearchOutcomeKind::Cut, SearchOutcomeKind::TimedOut),
    ] {
        record(
            &storage,
            at,
            &[outcome(1, first, 10), outcome(2, second, 10)],
        )
        .await;
    }

    let streaks = storage
        .indexer_search_outcomes()
        .streaks()
        .await
        .expect("streaks");

    assert_eq!(
        vec![(0, None), (3, Some(3))],
        streaks
            .iter()
            .map(|streak| (
                streak.timeouts_in_a_row,
                streak.streak.map(|run| run.count.get())
            ))
            .collect::<Vec<_>>(),
        "a run of cuts is no timeout and no failure, and cuts between timeouts leave the \
             run of timeouts whole",
    );
}

#[tokio::test]
async fn the_search_readers_leave_out_what_a_probe_recorded() {
    let (storage, _dir) = storage_with_two_indexers().await;
    let repo = storage.indexer_search_outcomes();
    for at in [100, 200, 300] {
        record(&storage, at, &[outcome(1, SearchOutcomeKind::TimedOut, 10)]).await;
    }
    record(
        &storage,
        400,
        &[outcome(2, SearchOutcomeKind::RateLimited, 10)],
    )
    .await;
    record_via(
        &storage,
        500,
        Via::Probe,
        &[outcome(1, SearchOutcomeKind::Answered, 10)],
    )
    .await;
    record_via(
        &storage,
        600,
        Via::Probe,
        &[outcome(2, SearchOutcomeKind::RateLimited, 10)],
    )
    .await;

    let read = repo.streak(1).await.expect("streak").expect("indexer 1");

    assert_eq!(
        (
            (3, Some(streak(3, 100))),
            HashMap::new(),
            HashMap::from([(1, 300), (2, 400)]),
        ),
        (
            (read.timeouts_in_a_row, read.streak),
            repo.answer_times(0).await.expect("answer times"),
            repo.last_searched_at().await.expect("last searches"),
        ),
        "a probe's outcome neither ends a run, nor counts as an answer or a search",
    );
}

#[tokio::test]
async fn a_search_stores_one_outcome_per_dialled_indexer() {
    let (storage, _dir) = storage_with_two_indexers().await;

    record(
        &storage,
        1_000,
        &[
            outcome(1, SearchOutcomeKind::Answered, 840),
            outcome(2, SearchOutcomeKind::TimedOut, 15_000),
        ],
    )
    .await;

    assert_eq!(
        vec![
            (1, 1_000, "answered".to_owned(), 840),
            (2, 1_000, "timed_out".to_owned(), 15_000),
        ],
        stored(&storage).await,
        "each dialled indexer's outcome is stored with the search time and its duration",
    );
}

#[tokio::test]
async fn answer_times_average_each_indexers_answered_searches_since_a_time() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, outcomes) in [
        (1_000, vec![outcome(1, SearchOutcomeKind::Answered, 20_000)]),
        (1_010, vec![outcome(1, SearchOutcomeKind::TimedOut, 28_000)]),
        (1_020, vec![outcome(1, SearchOutcomeKind::Answered, 28_001)]),
        (900, vec![outcome(1, SearchOutcomeKind::Answered, 100_000)]),
        (1_030, vec![outcome(2, SearchOutcomeKind::RateLimited, 500)]),
    ] {
        record(&storage, at, &outcomes).await;
    }

    assert_eq!(
        HashMap::from([(1, 24_001)]),
        storage
            .indexer_search_outcomes()
            .answer_times(1_000)
            .await
            .expect("answer times"),
        "the mean of the answered searches since the time, to the millisecond; an \
             indexer with no answered search there is absent",
    );
}

#[tokio::test]
async fn last_searched_at_is_each_indexers_newest_search_whatever_it_answered() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, outcomes) in [
        (1_000, vec![outcome(1, SearchOutcomeKind::Answered, 20_000)]),
        (1_020, vec![outcome(1, SearchOutcomeKind::TimedOut, 28_000)]),
        (1_010, vec![outcome(1, SearchOutcomeKind::Answered, 900)]),
    ] {
        record(&storage, at, &outcomes).await;
    }

    assert_eq!(
        HashMap::from([(1, 1_020)]),
        storage
            .indexer_search_outcomes()
            .last_searched_at()
            .await
            .expect("last searches"),
        "the newest search time, a timed-out one included; an indexer never searched \
             is absent",
    );
}

#[tokio::test]
async fn last_answered_at_is_each_indexers_newest_answered_search_never_a_probe() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, outcomes) in [
        (1_000, vec![outcome(1, SearchOutcomeKind::Answered, 900)]),
        (1_020, vec![outcome(1, SearchOutcomeKind::TimedOut, 28_000)]),
        (1_010, vec![outcome(1, SearchOutcomeKind::Answered, 800)]),
        (1_030, vec![outcome(2, SearchOutcomeKind::RateLimited, 500)]),
    ] {
        record(&storage, at, &outcomes).await;
    }
    record_via(
        &storage,
        1_040,
        Via::Probe,
        &[
            outcome(1, SearchOutcomeKind::Answered, 10),
            outcome(2, SearchOutcomeKind::Answered, 10),
        ],
    )
    .await;

    assert_eq!(
        HashMap::from([(1, 1_010)]),
        storage
            .indexer_search_outcomes()
            .last_answered_at()
            .await
            .expect("last answers"),
        "the newest answered search; a failed or rate-limited search and a passing probe \
             are no answer, and an indexer no search answered is absent",
    );
}

#[tokio::test]
async fn recording_an_indexer_deletes_its_outcomes_past_the_retention() {
    let (storage, _dir) = storage_with_two_indexers().await;
    let now = 10 * SEARCH_OUTCOME_RETENTION_SECS;
    let cutoff = now - SEARCH_OUTCOME_RETENTION_SECS;
    for (indexer, at) in [(1, cutoff - 1), (1, cutoff), (2, cutoff - 1)] {
        record(
            &storage,
            at,
            &[outcome(indexer, SearchOutcomeKind::Failed, 10)],
        )
        .await;
    }

    record(
        &storage,
        now,
        &[outcome(1, SearchOutcomeKind::RateLimited, 20)],
    )
    .await;

    assert_eq!(
        vec![
            (1, cutoff, "failed".to_owned(), 10),
            (2, cutoff - 1, "failed".to_owned(), 10),
            (1, now, "rate_limited".to_owned(), 20),
        ],
        stored(&storage).await,
        "the dialled indexer keeps the outcomes of the last 30 days, and an indexer the \
             search did not dial keeps all of its own",
    );
}

#[tokio::test]
async fn a_streak_counts_the_failures_since_the_last_answered_or_rate_limited_search() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, first, second) in [
        (100, SearchOutcomeKind::Failed, SearchOutcomeKind::Failed),
        (
            200,
            SearchOutcomeKind::Answered,
            SearchOutcomeKind::TimedOut,
        ),
        (
            300,
            SearchOutcomeKind::TimedOut,
            SearchOutcomeKind::RateLimited,
        ),
        (400, SearchOutcomeKind::Failed, SearchOutcomeKind::TimedOut),
    ] {
        record(
            &storage,
            at,
            &[outcome(1, first, 10), outcome(2, second, 10)],
        )
        .await;
    }

    let streaks = storage
        .indexer_search_outcomes()
        .streaks()
        .await
        .expect("streaks");

    assert_eq!(
        vec![
            super::IndexerStreak {
                indexer_id: 1,
                name: "The Pirate Bay".to_owned(),
                sit_out: None,
                streak: Some(streak(2, 300)),
                timeouts_in_a_row: 0,
            },
            super::IndexerStreak {
                indexer_id: 2,
                name: "RuTracker".to_owned(),
                sit_out: None,
                streak: Some(streak(1, 400)),
                timeouts_in_a_row: 1,
            },
        ],
        streaks,
        "a streak runs from the first failure after the last answered or rate-limited \
             search; one that never answered counts from its first record",
    );
}

#[tokio::test]
async fn timeouts_in_a_row_count_back_to_the_newest_search_that_did_not_time_out() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, first, second) in [
        (
            100,
            SearchOutcomeKind::TimedOut,
            SearchOutcomeKind::TimedOut,
        ),
        (200, SearchOutcomeKind::Failed, SearchOutcomeKind::TimedOut),
        (
            300,
            SearchOutcomeKind::TimedOut,
            SearchOutcomeKind::TimedOut,
        ),
        (
            400,
            SearchOutcomeKind::TimedOut,
            SearchOutcomeKind::TimedOut,
        ),
    ] {
        record(
            &storage,
            at,
            &[outcome(1, first, 10), outcome(2, second, 10)],
        )
        .await;
    }

    let streaks = storage
        .indexer_search_outcomes()
        .streaks()
        .await
        .expect("streaks");

    assert_eq!(
        vec![2, 4],
        streaks
            .iter()
            .map(|streak| streak.timeouts_in_a_row)
            .collect::<Vec<_>>(),
        "a failed search ends a run of timeouts",
    );
}

#[tokio::test]
async fn one_indexer_s_streak_is_read_whether_it_is_enabled_or_not() {
    let (storage, _dir) = storage_with_two_indexers().await;
    let repo = storage.indexer_search_outcomes();
    for at in [100, 200, 300] {
        record(&storage, at, &[outcome(2, SearchOutcomeKind::TimedOut, 10)]).await;
    }
    sqlx::query("UPDATE indexers SET enabled = 0 WHERE id = 2")
        .execute(storage.pool().write())
        .await
        .expect("disable");

    let listed = repo
        .streaks()
        .await
        .expect("streaks")
        .iter()
        .map(|streak| streak.indexer_id)
        .collect::<Vec<_>>();
    let disabled = repo.streak(2).await.expect("streak");
    let missing = repo.streak(3).await.expect("streak");

    assert_eq!(
        (vec![1], Some(3), None),
        (
            listed,
            disabled.map(|streak| streak.timeouts_in_a_row),
            missing
        ),
        "every enabled indexer is listed; one indexer is read enabled or not, and an \
             unknown one reads none",
    );
}

#[tokio::test]
async fn rate_limits_never_make_a_failing_streak() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for at in [100, 200, 300, 400] {
        record(
            &storage,
            at,
            &[outcome(1, SearchOutcomeKind::RateLimited, 10)],
        )
        .await;
    }

    let throttled = storage
        .indexer_search_outcomes()
        .streak(1)
        .await
        .expect("streak")
        .expect("indexer 1");

    assert_eq!(
        None, throttled.streak,
        "a run of rate limits is no run of failed searches",
    );
}

#[tokio::test]
async fn the_streak_starts_after_the_outcome_a_probe_or_test_ended_a_run_at() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for at in [100, 200, 300] {
        record(&storage, at, &[outcome(1, SearchOutcomeKind::TimedOut, 10)]).await;
    }
    sqlx::query(
        "UPDATE indexers SET failures_counted_after =
                 (SELECT MAX(id) FROM indexer_search_outcome WHERE indexer_id = 1) WHERE id = 1",
    )
    .execute(storage.pool().write())
    .await
    .expect("a Test ended the run");
    record(
        &storage,
        400,
        &[outcome(1, SearchOutcomeKind::TimedOut, 10)],
    )
    .await;

    let read = storage
        .indexer_search_outcomes()
        .streak(1)
        .await
        .expect("streak")
        .expect("indexer 1");

    assert_eq!(
        (Some(streak(1, 400)), 4),
        (read.streak, read.timeouts_in_a_row),
        "only the failure after the end makes the streak; the timeouts stay the searches'",
    );
}

#[tokio::test]
async fn the_count_starts_at_the_later_of_the_last_answer_and_the_end_of_a_run() {
    let (storage, _dir) = storage_with_two_indexers().await;
    for (at, kind) in [
        (100, SearchOutcomeKind::Failed),
        (200, SearchOutcomeKind::Answered),
        (300, SearchOutcomeKind::TimedOut),
        (400, SearchOutcomeKind::TimedOut),
    ] {
        record(&storage, at, &[outcome(1, kind, 10)]).await;
    }

    let mut read = Vec::new();
    for ended_after in [None, Some(100), Some(300), Some(400)] {
        sqlx::query(
            "UPDATE indexers SET failures_counted_after =
                     (SELECT id FROM indexer_search_outcome WHERE searched_at = ?1) WHERE id = 1",
        )
        .bind(ended_after)
        .execute(storage.pool().write())
        .await
        .expect("the end of a run is stored");
        let counted = storage
            .indexer_search_outcomes()
            .streak(1)
            .await
            .expect("streak")
            .expect("indexer 1");
        read.push((ended_after, counted.streak, counted.timeouts_in_a_row));
    }

    assert_eq!(
        vec![
            (None, Some(streak(2, 300)), 2),
            (Some(100), Some(streak(2, 300)), 2),
            (Some(300), Some(streak(1, 400)), 2),
            (Some(400), None, 2),
        ],
        read,
        "an end before the last answer changes nothing, one after it leaves only the later \
             failures, and the timeouts in a row never restart",
    );
}

// How many steps of `query`'s plan seek an indexer's outcomes on `index`; panics on one that
// scans any table but `indexers i`.
async fn seeks(storage: &Storage, query: &str, index: &str) -> usize {
    let steps: Vec<(i64, i64, i64, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
            .fetch_all(storage.pool().read())
            .await
            .expect("the query plan reads");
    assert!(
        steps
            .iter()
            .filter_map(|(_, _, _, detail)| detail.strip_prefix("SCAN "))
            .all(|table| table.split(' ').next() == Some("i")),
        "only the few indexers are scanned: {steps:?}",
    );
    steps
        .iter()
        .filter(|(_, _, _, detail)| detail.contains(&format!("{index} (indexer_id=?")))
        .count()
}

#[tokio::test]
async fn the_streaks_and_the_last_searches_seek_and_never_scan_the_outcomes() {
    let (storage, _dir) = storage_with_two_indexers().await;

    assert_eq!(
        (4, 1),
        (
            seeks(
                &storage,
                super::STREAKS,
                "idx_indexer_search_outcome_newest"
            )
            .await,
            seeks(
                &storage,
                super::LAST_SEARCHES,
                "idx_indexer_search_outcome_indexer"
            )
            .await,
        ),
        "each of the two counts seeks where it starts and then what came after, and a last \
             search is one seek",
    );
}

fn streak(count: u32, since: i64) -> super::Streak {
    super::Streak {
        count: std::num::NonZeroU32::new(count).expect("a non-zero count"),
        since,
    }
}
