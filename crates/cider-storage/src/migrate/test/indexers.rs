use std::path::Path;

use sqlx::Error as SqlxError;
use tempfile::TempDir;

use crate::pool::Pool;

use super::super::{MIGRATOR, run};
use super::{
    applied_versions, apply_through_version, fk_check_is_empty, migrated_pool, run_soft_rollback,
    schema_objects, soft_rollback_through, unix_now,
};

const PRE_MIXTAPE_REMOVAL_VERSION: i64 = 91;

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexerRows {
    indexers: Vec<(i64, String)>,
    session_indexer_ids: Vec<i64>,
    grab_labels: Vec<(String, Option<String>)>,
    blocklist_labels: Vec<(String, Option<String>)>,
}

async fn mixtape_removal_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_MIXTAPE_REMOVAL_VERSION).await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (10, 'MixtapeTorrent', 'mixtape_torrent', 'http://www.mixtapetorrent.com/',
                     '[\"3010\"]', 1, 30, 1),
                    (11, 'Mixtape spare', 'mixtape_torrent', 'http://mt.example/',
                     '[\"3010\"]', 0, 40, 2),
                    (12, 'RuTracker', 'rutracker', 'https://rutracker.org/',
                     '[\"2040\"]', 1, 20, 3)",
    )
    .execute(pool.write())
    .await
    .expect("the indexers are seeded");
    sqlx::query(
        "INSERT INTO tracker_sessions (indexer_id, session_enc, updated_at)
             VALUES (10, x'01', 4), (12, x'02', 5)",
    )
    .execute(pool.write())
    .await
    .expect("the tracker sessions are seeded");
    sqlx::query(
        "INSERT INTO grab_history (release_id, title, indexer, download_client, status, grabbed_at)
             VALUES ('rid-mixtape', 'DJ Drama - Dedication 3', 'MixtapeTorrent', 1, 'failed', 6)",
    )
    .execute(pool.write())
    .await
    .expect("the grab is seeded");
    sqlx::query(
        "INSERT INTO download_blocklist (release_id, title, reason, indexer, blocklisted_at)
             VALUES ('rid-mixtape', 'DJ Drama - Dedication 3', 'stalled past the TTL',
                     'MixtapeTorrent', 7)",
    )
    .execute(pool.write())
    .await
    .expect("the blocklist entry is seeded");
    pool
}

async fn indexer_rows(pool: &Pool) -> IndexerRows {
    IndexerRows {
        indexers: sqlx::query_as("SELECT id, kind FROM indexers ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the indexers read"),
        session_indexer_ids: sqlx::query_scalar(
            "SELECT indexer_id FROM tracker_sessions ORDER BY indexer_id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the tracker sessions read"),
        grab_labels: sqlx::query_as("SELECT release_id, indexer FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the grabs read"),
        blocklist_labels: sqlx::query_as(
            "SELECT release_id, indexer FROM download_blocklist ORDER BY id",
        )
        .fetch_all(pool.read())
        .await
        .expect("the blocklist entries read"),
    }
}

#[tokio::test]
async fn s2_0092_deletes_every_mixtape_torrent_indexer_with_its_session_and_keeps_its_label_rows() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = mixtape_removal_pool(&dir).await;

    run(&pool).await.expect("0092 applies");

    let label_rows = vec![("rid-mixtape".to_owned(), Some("MixtapeTorrent".to_owned()))];
    assert_eq!(
        (
            IndexerRows {
                indexers: vec![(12, "rutracker".to_owned())],
                session_indexer_ids: vec![12],
                grab_labels: label_rows.clone(),
                blocklist_labels: label_rows,
            },
            true,
        ),
        (indexer_rows(&pool).await, fk_check_is_empty(&pool).await),
        "0092 deletes both mixtape_torrent indexers and the first one's session, and \
             keeps the other indexer, its session, and the grab and blocklist entry that \
             name the deleted indexer by its label",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_indexer_search_outcomes_go_with_their_indexer() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = migrated_pool(&dir).await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (1, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (2, 'RuTracker', 'rutracker', 'https://rutracker.org/',
                     '[\"2040\"]', 1, 20, 2)",
    )
    .execute(pool.write())
    .await
    .expect("the indexers are seeded");
    sqlx::query(
        "INSERT INTO indexer_search_outcome
                 (indexer_id, searched_at, outcome, duration_ms, via)
             VALUES (1, 100, 'answered', 840, 'search'), (2, 100, 'timed_out', 15000, 'search'),
                    (2, 200, 'failed', 120, 'search')",
    )
    .execute(pool.write())
    .await
    .expect("the outcomes are recorded");
    let unknown_outcome = sqlx::query(
        "INSERT INTO indexer_search_outcome
                 (indexer_id, searched_at, outcome, duration_ms, via)
             VALUES (1, 300, 'slow', 10, 'search')",
    )
    .execute(pool.write())
    .await
    .is_err();

    sqlx::query("DELETE FROM indexers WHERE id = 2")
        .execute(pool.write())
        .await
        .expect("the indexer is deleted");
    let kept: Vec<(i64, String)> =
        sqlx::query_as("SELECT indexer_id, outcome FROM indexer_search_outcome ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the outcomes read");

    assert_eq!(
        (true, vec![(1, "answered".to_owned())]),
        (unknown_outcome, kept),
        "an outcome outside the stored vocabulary is refused, and a deleted \
             indexer's outcomes go with it",
    );
    pool.close().await;
}

const PRE_THROTTLE_VERSION: i64 = 114;
const THROTTLE_VERSION: i64 = 115;

async fn throttle_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_THROTTLE_VERSION).await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (7, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1)",
    )
    .execute(pool.write())
    .await
    .expect("an indexer is seeded");
    pool
}

async fn indexer_names(pool: &Pool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT id, name FROM indexers ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the indexers read")
}

#[tokio::test]
async fn s2_0115_starts_every_indexer_unthrottled_and_keeps_its_columns_paired() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = throttle_pool(&dir).await;

    apply_through_version(&pool, THROTTLE_VERSION).await;

    let throttles: Vec<(Option<i64>, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT throttled_since, throttled_until, last_passed_test_at FROM indexers",
    )
    .fetch_all(pool.read())
    .await
    .expect("the throttles read");
    assert_eq!(vec![(None, None, None)], throttles);
    let half = sqlx::query("UPDATE indexers SET throttled_until = 50 WHERE id = 7")
        .execute(pool.write())
        .await;
    assert!(half.is_err(), "a throttle end needs its start: {half:?}");
    sqlx::query("UPDATE indexers SET throttled_since = 10, throttled_until = 50 WHERE id = 7")
        .execute(pool.write())
        .await
        .expect("a whole throttle is stored");
    pool.close().await;
}

#[tokio::test]
async fn s2_0115_soft_rollback_restores_the_0114_schema_and_keeps_every_indexer() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = throttle_pool(&dir).await;
    let pre_throttle_schema = schema_objects(&pool).await;
    let indexers = indexer_names(&pool).await;
    apply_through_version(&pool, THROTTLE_VERSION).await;
    sqlx::query(
        "UPDATE indexers SET throttled_since = 10, throttled_until = 50, last_passed_test_at = 40",
    )
    .execute(pool.write())
    .await
    .expect("an indexer is throttled");
    run(&pool).await.expect("0116 to the newest apply");

    run_soft_rollback(&pool, &soft_rollback_through(115)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        indexer_names(&pool).await,
    );
    run(&pool).await.expect("0115 applies again");

    assert_eq!(
        (
            (1..=PRE_THROTTLE_VERSION).collect::<Vec<_>>(),
            pre_throttle_schema,
            indexers,
        ),
        rolled_back,
        "the rollback leaves the earlier versions, exactly their schema and every indexer",
    );
    pool.close().await;
}

const PRE_OUTCOME_CAUSES_VERSION: i64 = 120;

type SearchOutcomeRow = (i64, i64, i64, String, i64);

async fn outcome_causes_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_OUTCOME_CAUSES_VERSION).await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (1, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (2, 'slskd', 'soulseek', 'http://slskd.example/', '[]', 1, 20, 2)",
    )
    .execute(pool.write())
    .await
    .expect("the indexers are seeded");
    sqlx::query(
        "INSERT INTO indexer_search_outcome (id, indexer_id, searched_at, outcome, duration_ms)
             VALUES (1, 1, 100, 'answered', 840), (2, 1, 200, 'timed_out', 28000),
                    (3, 2, 300, 'rate_limited', 500), (4, 2, 400, 'failed', 120)",
    )
    .execute(pool.write())
    .await
    .expect("the outcomes are recorded");
    pool
}

async fn search_outcome_rows(pool: &Pool) -> Vec<SearchOutcomeRow> {
    sqlx::query_as(
        "SELECT id, indexer_id, searched_at, outcome, duration_ms
               FROM indexer_search_outcome ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the outcomes read")
}

async fn outcome_origins(pool: &Pool) -> Vec<(i64, String, Option<String>)> {
    sqlx::query_as("SELECT id, via, cache FROM indexer_search_outcome ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the outcome origins read")
}

async fn record_outcome(
    pool: &Pool,
    id: i64,
    outcome: &str,
    via: &str,
    cache: Option<&str>,
) -> Result<(), SqlxError> {
    sqlx::query(
        "INSERT INTO indexer_search_outcome
                 (id, indexer_id, searched_at, outcome, duration_ms, via, cache)
             VALUES (?1, 1, ?1 * 100, ?2, 10, ?3, ?4)",
    )
    .bind(id)
    .bind(outcome)
    .bind(via)
    .bind(cache)
    .execute(pool.write())
    .await
    .map(|_done| ())
}

#[tokio::test]
async fn s2_0121_keeps_every_outcome_as_a_search_and_admits_the_typed_causes() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = outcome_causes_pool(&dir).await;
    let before = search_outcome_rows(&pool).await;

    run(&pool).await.expect("0121 applies");
    let kept = (
        search_outcome_rows(&pool).await,
        outcome_origins(&pool).await,
    );
    let mut admitted = Vec::new();
    for (id, outcome, via, cache) in [
        (5, "cut", "search", None),
        (6, "challenged", "search", None),
        (7, "auth_refused", "search", None),
        (8, "unreachable", "search", None),
        (9, "malformed", "search", None),
        (10, "answered", "search", Some("hit")),
        (11, "answered", "probe", Some("miss")),
    ] {
        admitted.push(record_outcome(&pool, id, outcome, via, cache).await.is_ok());
    }
    let mut refused = Vec::new();
    for (id, outcome, via, cache) in [
        (12, "slow", "search", None),
        (13, "answered", "loop", None),
        (14, "answered", "search", Some("stale")),
    ] {
        refused.push(
            record_outcome(&pool, id, outcome, via, cache)
                .await
                .is_err(),
        );
    }
    let indexed = schema_objects(&pool)
        .await
        .iter()
        .any(|(kind, name, _sql)| kind == "index" && name == "idx_indexer_search_outcome_indexer");

    assert_eq!(
        (
            (
                before,
                (1..=4)
                    .map(|id| (id, "search".to_owned(), None))
                    .collect::<Vec<_>>(),
            ),
            vec![true; 7],
            vec![true; 3],
            true,
        ),
        (kept, admitted, refused, indexed),
        "every outcome keeps its id and columns and reads as a search with no cache \
             status; the typed causes, a cut, a probe and a cache status are admitted, \
             anything else is refused, and the index stands again",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0121_soft_rollback_restores_the_0120_schema_and_records_each_cause_failed() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = outcome_causes_pool(&dir).await;
    let pre_outcome_causes_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0121 applies");
    for (id, outcome, via, cache) in [
        (5, "cut", "search", None),
        (6, "challenged", "search", None),
        (7, "auth_refused", "search", None),
        (8, "unreachable", "search", None),
        (9, "malformed", "search", None),
        (10, "answered", "probe", None),
        (11, "answered", "search", Some("hit")),
    ] {
        record_outcome(&pool, id, outcome, via, cache)
            .await
            .expect("an outcome 0121 admits is recorded");
    }

    run_soft_rollback(&pool, &soft_rollback_through(121)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        search_outcome_rows(&pool).await,
    );
    run(&pool).await.expect("0121 applies again");

    let row = |id: i64, indexer_id: i64, outcome: &str, duration_ms: i64| {
        (id, indexer_id, id * 100, outcome.to_owned(), duration_ms)
    };
    let expected = vec![
        row(1, 1, "answered", 840),
        row(2, 1, "timed_out", 28_000),
        row(3, 2, "rate_limited", 500),
        row(4, 2, "failed", 120),
        row(6, 1, "failed", 10),
        row(7, 1, "failed", 10),
        row(8, 1, "failed", 10),
        row(9, 1, "failed", 10),
        row(11, 1, "answered", 10),
    ];
    assert_eq!(
        (
            (
                (1..=PRE_OUTCOME_CAUSES_VERSION).collect::<Vec<_>>(),
                pre_outcome_causes_schema,
                expected.clone(),
            ),
            expected,
        ),
        (rolled_back, search_outcome_rows(&pool).await),
        "the rollback leaves versions 1 to 120 and exactly the 0120 schema, deletes the cut \
             searches and the probes, records every typed cause as failed and keeps every other \
             outcome with its id, and a redeploy changes no row",
    );
    pool.close().await;
}

const PRE_SIT_OUT_VERSION: i64 = 121;
const SEEDED_AT: i64 = 1_000_000;
// Production's stored reason for its challenged RuTracker row, verbatim.
const PRODUCTION_CHALLENGE: &str = "indexer auth failed: RuTracker is behind a Cloudflare bot challenge for this server's IP, which cider cannot pass; a bb_session cookie will not help while the site itself is challenged — try another mirror URL (rutracker.net, rutracker.nl) or disable the indexer";
const BLOCKED_REASON: &str = "indexer url host must not be a loopback or private address \
                                  unless Allow local-network addresses is turned on in \
                                  Settings → Network";

// `(id, cause, since, until, strikes, detail length, judge)` of a row's run.
type RunRow = (
    i64,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

// `(id, health, last_error, throttled_since, throttled_until, last_passed_test_at)`.
type HealthRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

struct Seeded {
    id: i64,
    name: &'static str,
    auth_kind: &'static str,
    health: Option<&'static str>,
    last_error: Option<String>,
    checked_at: Option<i64>,
    throttle: Option<(i64, i64)>,
}

fn seeded(id: i64, name: &'static str, health: &'static str, last_error: &str) -> Seeded {
    Seeded {
        id,
        name,
        auth_kind: "none",
        health: Some(health),
        last_error: (!last_error.is_empty() || health == "unhealthy")
            .then(|| last_error.to_owned()),
        checked_at: Some(SEEDED_AT),
        throttle: None,
    }
}

fn sit_out_fixtures() -> Vec<Seeded> {
    vec![
        Seeded {
            throttle: Some((SEEDED_AT - 50, SEEDED_AT + 550)),
            checked_at: Some(SEEDED_AT - 100),
            ..seeded(1, "The Pirate Bay", "healthy", "")
        },
        Seeded {
            throttle: Some((SEEDED_AT - 10, SEEDED_AT + 110)),
            ..seeded(2, "Probe throttled", "healthy", "")
        },
        Seeded {
            checked_at: Some(SEEDED_AT - 5),
            ..seeded(
                3,
                "Slow",
                "unhealthy",
                "indexer timed out 3 searches in a row",
            )
        },
        Seeded {
            auth_kind: "form_login",
            checked_at: Some(1_795_326_601),
            ..seeded(4, "RuTracker", "unhealthy", PRODUCTION_CHALLENGE)
        },
        seeded(5, "Refused", "unhealthy", "indexer auth failed: bad key"),
        Seeded {
            throttle: Some((SEEDED_AT - 10, SEEDED_AT + 500)),
            ..seeded(
                6,
                "Both",
                "unhealthy",
                "indexer unreachable: connection refused",
            )
        },
        Seeded {
            checked_at: None,
            ..seeded(
                7,
                "Never checked",
                "unhealthy",
                "indexer parse error (MissingField): caps",
            )
        },
        seeded(8, "Long", "unhealthy", &"x".repeat(600)),
        seeded(9, "Blocked", "unhealthy", BLOCKED_REASON),
        seeded(10, "Healthy", "healthy", ""),
        seeded(11, "Empty", "unhealthy", ""),
    ]
}

// At 0121: the fixtures, their search outcomes, a tracker session and a grab of one of them.
async fn sit_out_pool(path: &Path, form_login_secret: Option<Vec<u8>>) -> Pool {
    let pool = Pool::open(path).await.expect("the database opens");
    apply_through_version(&pool, PRE_SIT_OUT_VERSION).await;
    for row in sit_out_fixtures() {
        sqlx::query(
            "INSERT INTO indexers
                     (id, name, kind, url, auth_kind, auth_secret_enc, categories, enabled,
                      priority, created_at, last_health_check_at, health, last_error,
                      throttled_since, throttled_until)
                 VALUES (?1, ?2, 'torznab', 'https://indexer.example/api', ?3, ?4, '[]', 1, 10,
                         1, ?5, ?6, ?7, ?8, ?9)",
        )
        .bind(row.id)
        .bind(row.name)
        .bind(row.auth_kind)
        .bind(
            (row.auth_kind == "form_login")
                .then(|| form_login_secret.clone())
                .flatten(),
        )
        .bind(row.checked_at)
        .bind(row.health)
        .bind(row.last_error)
        .bind(row.throttle.map(|(since, _)| since))
        .bind(row.throttle.map(|(_, until)| until))
        .execute(pool.write())
        .await
        .expect("an indexer is seeded");
    }
    for (indexer, at, outcome) in [
        (1, SEEDED_AT - 60, "rate_limited"),
        (1, SEEDED_AT - 40, "rate_limited"),
        (1, SEEDED_AT - 30, "rate_limited"),
        (3, SEEDED_AT - 30, "timed_out"),
        (3, SEEDED_AT - 20, "timed_out"),
        (3, SEEDED_AT - 10, "timed_out"),
        (6, SEEDED_AT - 10, "timed_out"),
    ] {
        sqlx::query(
            "INSERT INTO indexer_search_outcome
                     (indexer_id, searched_at, outcome, duration_ms, via)
                 VALUES (?1, ?2, ?3, 10, 'search')",
        )
        .bind(indexer)
        .bind(at)
        .bind(outcome)
        .execute(pool.write())
        .await
        .expect("an outcome is recorded");
    }
    sqlx::query(
        "INSERT INTO tracker_sessions (indexer_id, session_enc, expires_at, updated_at)
             VALUES (4, x'00', NULL, 1)",
    )
    .execute(pool.write())
    .await
    .expect("a session is stored");
    sqlx::query(
        "INSERT INTO grab_history
                 (release_id, title, indexer, download_client, status, grabbed_at, indexer_id)
             VALUES ('rid', 'Release', 'The Pirate Bay', 1, 'imported', 1, 1)",
    )
    .execute(pool.write())
    .await
    .expect("a grab is recorded");
    pool
}

// Every child an indexer row has: its sessions, its outcomes and the grabs naming it.
async fn indexer_children(pool: &Pool) -> (Vec<(i64, i64)>, Vec<(i64, i64)>, Vec<Option<i64>>) {
    let sessions = sqlx::query_as("SELECT indexer_id, updated_at FROM tracker_sessions")
        .fetch_all(pool.read())
        .await
        .expect("the sessions read");
    let outcomes = sqlx::query_as("SELECT id, indexer_id FROM indexer_search_outcome ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the outcomes read");
    let grabs = sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the grabs read");
    (sessions, outcomes, grabs)
}

async fn run_rows(pool: &Pool) -> Vec<RunRow> {
    sqlx::query_as(
        "SELECT id, sit_out_cause, sit_out_since, sit_out_until, sit_out_strikes,
                    length(sit_out_detail), sit_out_judge
               FROM indexers ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the runs read")
}

async fn health_rows(pool: &Pool) -> Vec<HealthRow> {
    sqlx::query_as(
        "SELECT id, health, last_error, throttled_since, throttled_until, last_passed_test_at
               FROM indexers ORDER BY id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the stored health reads")
}

#[tokio::test]
async fn s2_0122_keeps_every_session_outcome_and_grab_of_an_indexer() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
    let before = indexer_children(&pool).await;

    run(&pool).await.expect("0122 applies");

    assert_eq!(
        before,
        indexer_children(&pool).await,
        "0122 never rebuilds indexers, so its sessions, outcomes and grabs stay as they \
             were",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0122_folds_health_and_throttle_into_one_run_and_drops_their_columns() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
    let started = unix_now();

    run(&pool).await.expect("0122 applies");
    let runs = run_rows(&pool).await;
    let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('indexers')")
        .fetch_all(pool.read())
        .await
        .expect("the columns read");
    let unchecked_since = runs[6].2.expect("a run of the never-checked row");

    assert_eq!(
        backfilled_runs(unchecked_since),
        runs,
        "each throttle and stored unhealthy row becomes its run: a throttle keeps its times \
             and counts its rate limits, at least one; a bench by its three timeouts; a \
             challenge before its refused-login prefix, held 6 h on a form login; unhealthy \
             wins over a throttle; a reason is cut to 500 characters and never empty",
    );
    assert!(
        (started..=unix_now()).contains(&unchecked_since),
        "a row never checked starts its run at the upgrade",
    );
    assert!(
        !columns.iter().any(|column| matches!(
            column.as_str(),
            "health" | "last_error" | "throttled_since" | "throttled_until" | "last_passed_test_at"
        )),
        "{columns:?}"
    );
    pool.close().await;
}

fn backfilled_runs(unchecked_since: i64) -> Vec<RunRow> {
    let run = |id, cause: &str, since, until, strikes, length, judge: &str| {
        (
            id,
            Some(cause.to_owned()),
            Some(since),
            Some(until),
            Some(strikes),
            Some(length),
            Some(judge.to_owned()),
        )
    };
    let challenge_length = i64::try_from(PRODUCTION_CHALLENGE.chars().count()).expect("a length");
    let blocked_length = i64::try_from(BLOCKED_REASON.chars().count()).expect("a length");
    vec![
        run(
            1,
            "rate_limited",
            SEEDED_AT - 50,
            SEEDED_AT + 550,
            2,
            20,
            "search",
        ),
        run(
            2,
            "rate_limited",
            SEEDED_AT - 10,
            SEEDED_AT + 110,
            1,
            20,
            "search",
        ),
        run(
            3,
            "timed_out",
            SEEDED_AT - 5,
            SEEDED_AT + 115,
            1,
            37,
            "search",
        ),
        run(
            4,
            "challenged",
            1_795_326_601,
            1_795_326_601 + 21_600,
            1,
            challenge_length,
            "probe",
        ),
        run(
            5,
            "auth_refused",
            SEEDED_AT,
            SEEDED_AT + 900,
            1,
            28,
            "probe",
        ),
        run(6, "unreachable", SEEDED_AT, SEEDED_AT + 900, 1, 39, "probe"),
        run(
            7,
            "malformed",
            unchecked_since,
            unchecked_since + 900,
            1,
            40,
            "probe",
        ),
        run(8, "failed", SEEDED_AT, SEEDED_AT + 900, 1, 500, "probe"),
        run(
            9,
            "blocked",
            SEEDED_AT,
            SEEDED_AT,
            1,
            blocked_length,
            "probe",
        ),
        (10, None, None, None, None, None, None),
        run(11, "failed", SEEDED_AT, SEEDED_AT + 900, 1, 18, "probe"),
    ]
}

#[cfg(feature = "crypto")]
#[tokio::test]
async fn s2_0122_backfilled_runs_read_back_through_the_indexer_list() {
    use cider_common::crypto::Encryptor;
    use cider_core::{FormLoginCredential, IndexerAuth};

    use crate::repo::SourceCause;
    use crate::storage::Storage;

    let dir = TempDir::new().expect("a temp dir is created");
    let path = dir.path().join(crate::config::DB_FILE_NAME);
    let secret = Encryptor::load(dir.path())
        .expect("a key is made")
        .encrypt(
            &serde_json::to_vec(&IndexerAuth::FormLogin(FormLoginCredential::new(
                "alice".to_owned(),
                "hunter2".to_owned(),
            )))
            .expect("the credential encodes"),
        )
        .expect("the credential encrypts");
    sit_out_pool(&path, Some(secret)).await.close().await;

    let storage = Storage::open(&path).await.expect("0122 applies");
    let listed = storage
        .indexers()
        .list()
        .await
        .expect("every backfilled row decodes");

    assert_eq!(
        vec![
            Some(SourceCause::RateLimited),
            Some(SourceCause::RateLimited),
            Some(SourceCause::TimedOut),
            Some(SourceCause::Challenged),
            Some(SourceCause::AuthRefused),
            Some(SourceCause::Unreachable),
            Some(SourceCause::Malformed),
            Some(SourceCause::Failed),
            Some(SourceCause::Blocked),
            None,
            Some(SourceCause::Failed),
        ],
        listed
            .iter()
            .map(|record| record.sit_out.as_ref().map(crate::repo::SitOut::cause))
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        (PRODUCTION_CHALLENGE, "no reason recorded"),
        (
            listed[3]
                .sit_out
                .as_ref()
                .map(|run| run.detail().as_str())
                .expect("RuTracker's run"),
            listed[10]
                .sit_out
                .as_ref()
                .map(|run| run.detail().as_str())
                .expect("the empty reason's run"),
        ),
        "production's challenge text reads back verbatim",
    );
    storage.close().await;
}

#[tokio::test]
async fn s2_0122_soft_rollback_restores_0121_and_a_redeploy_changes_no_run() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = sit_out_pool(&dir.path().join("c.db"), None).await;
    let pre_sit_out_schema = schema_objects(&pool).await;
    let children = indexer_children(&pool).await;
    run(&pool).await.expect("0122 applies");
    let deployed = run_rows(&pool).await;
    sqlx::query(
        "UPDATE indexers SET sit_out_cause = 'challenged', sit_out_judge = 'probe',
                    sit_out_detail = 'indexer behind a bot challenge (403 Forbidden)'
              WHERE id = 5",
    )
    .execute(pool.write())
    .await
    .expect("a challenge in the new wording");
    sqlx::query("UPDATE indexers SET auth_kind = 'form_login' WHERE id = 5")
        .execute(pool.write())
        .await
        .expect("a form login");

    run_soft_rollback(&pool, &soft_rollback_through(122)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        indexer_children(&pool).await,
    );
    let health = health_rows(&pool).await;
    sqlx::query("UPDATE indexers SET auth_kind = 'none' WHERE id = 5")
        .execute(pool.write())
        .await
        .expect("back to no login");
    run(&pool).await.expect("0122 applies again");

    let unhealthy = |id, reason: &str| {
        (
            id,
            Some("unhealthy".to_owned()),
            Some(reason.to_owned()),
            None,
            None,
            None,
        )
    };
    assert_eq!(
        (
            (
                (1..=PRE_SIT_OUT_VERSION).collect::<Vec<_>>(),
                pre_sit_out_schema,
                children,
            ),
            vec![
                (
                    1,
                    None,
                    None,
                    Some(SEEDED_AT - 50),
                    Some(SEEDED_AT + 550),
                    None
                ),
                (
                    2,
                    None,
                    None,
                    Some(SEEDED_AT - 10),
                    Some(SEEDED_AT + 110),
                    None
                ),
                unhealthy(3, "indexer timed out 3 searches in a row"),
                unhealthy(4, PRODUCTION_CHALLENGE),
                unhealthy(
                    5,
                    "indexer auth failed: indexer behind a bot challenge (403 Forbidden)"
                ),
            ],
        ),
        (rolled_back, health[..5].to_vec()),
        "the rollback leaves versions 1 to 121 and exactly the 0121 table with its \
             children; a rate limit is a throttle again, any other run stored unhealthy with its \
             reason, a form login's challenge under the refused-login prefix 0121's hold reads",
    );
    assert_eq!(
        deployed
            .iter()
            .map(|row| (row.0, row.1.clone(), row.4))
            .collect::<Vec<_>>()[..4]
            .to_vec(),
        run_rows(&pool)
            .await
            .iter()
            .map(|row| (row.0, row.1.clone(), row.4))
            .collect::<Vec<_>>()[..4]
            .to_vec(),
        "a redeploy folds the rolled-back rows into the same runs",
    );
    pool.close().await;
}

const PRE_MISSED_SOURCES_VERSION: i64 = 122;

async fn search_outcome_reasons(pool: &Pool) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT subject_id, reason FROM activity_event
              WHERE kind = 'search_outcome' ORDER BY subject_id",
    )
    .fetch_all(pool.read())
    .await
    .expect("the stored outcomes read")
}

#[tokio::test]
async fn s2_0123_soft_rollback_drops_the_missed_counts_and_what_0122_cannot_read() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_MISSED_SOURCES_VERSION).await;
    let pre_missed_schema = schema_objects(&pool).await;
    run(&pool).await.expect("0123 applies");
    for (subject_id, reason) in [(1, "sources_unavailable"), (2, "no_results")] {
        sqlx::query(
            "INSERT INTO activity_event (at, subject_kind, subject_id, kind, reason, detail)
                 VALUES (1, 'movie', ?1, 'search_outcome', ?2, NULL)",
        )
        .bind(subject_id)
        .bind(reason)
        .execute(pool.write())
        .await
        .expect("a search outcome is stored");
    }

    run_soft_rollback(&pool, &soft_rollback_through(123)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        search_outcome_reasons(&pool).await,
    );
    run(&pool).await.expect("0123 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_MISSED_SOURCES_VERSION).collect::<Vec<_>>(),
                pre_missed_schema,
                vec![(2, "no_results".to_owned())],
            ),
            vec![(2, "no_results".to_owned())],
        ),
        (rolled_back, search_outcome_reasons(&pool).await),
        "the rollback leaves versions 1 to 122 and the 0122 schema, drops only the outcome \
             no source could answer, and a redeploy changes nothing",
    );
    pool.close().await;
}

#[tokio::test]
async fn the_newest_outcome_index_comes_and_goes_and_every_outcome_stays() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = outcome_causes_pool(&dir).await;
    let version = MIGRATOR
        .iter()
        .find(|migration| migration.description == "newest outcome index")
        .expect("the migration ships")
        .version;
    apply_through_version(&pool, version - 1).await;
    let earlier = (applied_versions(&pool).await, schema_objects(&pool).await);
    let outcomes = search_outcome_rows(&pool).await;

    apply_through_version(&pool, version).await;
    let migrated = (
        schema_objects(&pool).await,
        search_outcome_rows(&pool).await,
    );
    run(&pool).await.expect("every newer migration applies");
    let oldest = u32::try_from(version).expect("a version is small");
    run_soft_rollback(&pool, &soft_rollback_through(oldest)).await;
    let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
    let kept = search_outcome_rows(&pool).await;
    apply_through_version(&pool, version).await;

    let index = (
        "index".to_owned(),
        "idx_indexer_search_outcome_newest".to_owned(),
    );
    assert_eq!(
        (
            vec![index],
            outcomes.clone(),
            earlier.clone(),
            outcomes,
            true
        ),
        (
            migrated
                .0
                .iter()
                .filter(|object| !earlier.1.contains(object))
                .map(|(kind, name, _sql)| (kind.clone(), name.clone()))
                .collect(),
            migrated.1,
            rolled_back,
            kept,
            schema_objects(&pool).await == migrated.0,
        ),
        "the migration adds one index and changes no outcome, the rollback takes that index \
             back alone, and a redeploy builds it again",
    );
    pool.close().await;
}
