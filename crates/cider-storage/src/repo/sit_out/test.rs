#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::num::NonZeroU32;
use std::time::Duration;

use crate::error::StorageError;
use crate::pool::contention::run_against_a_held_write_lock;
use crate::repo::{IndexerSearchOutcome, SearchOutcomeKind};
use crate::storage::Storage;
use crate::test_util::{TestStorage, storage};

use super::{
    Failure, Judge, ProbeReport, ProbeVerdict, Prober, Rung, SearchDial, SitOut, SitOutChange,
    SitOutDetail, SitOutNote, SourceCause,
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
    let until = |cause, form_login| begun(&failure(cause, Judge::Probe), form_login).until() - NOW;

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
            SitOutDetail::new("indexer unreachable (https://tracker.example/api?apikey=s3cret)")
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

async fn searches(storage: &Storage, id: i64, kinds: &[SearchOutcomeKind]) -> Vec<SitOutChange> {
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

#[cfg(feature = "crypto")]
#[tokio::test]
async fn an_edit_makes_a_run_due_but_never_ends_one_nor_touches_a_rate_limit() {
    use cider_core::IndexerTimeout;

    use crate::repo::IndexerUpdate;

    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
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
    let address = IndexerUpdate {
        url: Some("https://moved.example/api".to_owned()),
        ..IndexerUpdate::default()
    };
    let timeout = IndexerUpdate {
        timeout_secs: Some(IndexerTimeout::MAX),
        ..IndexerUpdate::default()
    };
    let name = IndexerUpdate {
        name: Some("renamed".to_owned()),
        url: Some("https://indexer.example/api".to_owned()),
        enabled: Some(false),
        ..IndexerUpdate::default()
    };

    for id in [limited, refused, slow] {
        repo.update(id, &name, at)
            .await
            .expect("an edit of no dial setting");
    }
    let untouched = (
        stored_run(&storage, limited).await,
        stored_run(&storage, refused).await,
        stored_run(&storage, slow).await,
    );
    repo.update(limited, &address, at)
        .await
        .expect("an address edit of a rate-limited row");
    repo.update(refused, &timeout, at)
        .await
        .expect("a timeout edit of a refused row");
    let refused_after_timeout = stored_run(&storage, refused).await;
    repo.update(refused, &address, at)
        .await
        .expect("an address edit of a refused row");
    repo.update(slow, &timeout, at)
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
