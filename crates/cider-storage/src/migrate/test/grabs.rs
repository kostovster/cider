use tempfile::TempDir;

use crate::pool::Pool;

use super::super::run;
use super::{
    applied_versions, apply_through_version, migrated_pool, run_soft_rollback, schema_objects,
    seed, seed_series, soft_rollback_through, table_count,
};

#[tokio::test]
async fn migration_0056_creates_the_blocklist_table() {
    let dir = TempDir::new().expect("tempdir");
    let pool = migrated_pool(&dir).await;
    assert_eq!(
        1,
        table_count(&pool, "download_blocklist").await,
        "0056 must create the download_blocklist table",
    );
    pool.close().await;
}

#[tokio::test]
async fn migration_0056_backfills_grab_links_and_freezes_only_live_grabs() {
    const GRAB_SQL: &str = "INSERT INTO grab_history
                 (release_id, title, download_client, target_kind, target_id, status, grabbed_at)
             VALUES (?1, 'Ep1 Release', 1, 'series', ?2, 'grabbed', ?3) RETURNING id";
    const EH_SQL: &str = "INSERT INTO episode_history (episode_id, kind, release_title, created_at)
             VALUES (?1, ?2, ?3, 1) RETURNING id";

    async fn grab_id_of(pool: &Pool, eh_id: i64) -> Option<i64> {
        sqlx::query_scalar("SELECT grab_id FROM episode_history WHERE id = ?1")
            .bind(eh_id)
            .fetch_one(pool.read())
            .await
            .expect("grab_id lookup")
    }

    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    // Seed at the pre-0056 schema: episode_history has no `grab_id` column yet.
    apply_through_version(&pool, 55).await;
    let (series_id, _season_id, episode_id) = seed_series(&pool).await;

    // Two grabs for the series share the release title — the backfill must
    // pick the newest.
    let _older: i64 = sqlx::query_scalar(GRAB_SQL)
        .bind("rid-older")
        .bind(series_id)
        .bind(100)
        .fetch_one(pool.write())
        .await
        .expect("older grab");
    let newest: i64 = sqlx::query_scalar(GRAB_SQL)
        .bind("rid-newest")
        .bind(series_id)
        .bind(200)
        .fetch_one(pool.write())
        .await
        .expect("newest grab");

    // Three legacy episode_history rows, inserted without the not-yet-existing
    // `grab_id` column: a matching grabbed row, a grabbed row whose title
    // matches no grab, and a non-grabbed row.
    let matched: i64 = sqlx::query_scalar(EH_SQL)
        .bind(episode_id)
        .bind("grabbed")
        .bind("Ep1 Release")
        .fetch_one(pool.write())
        .await
        .expect("matched grabbed row");
    let unmatched: i64 = sqlx::query_scalar(EH_SQL)
        .bind(episode_id)
        .bind("grabbed")
        .bind("No Such Grab")
        .fetch_one(pool.write())
        .await
        .expect("unmatched grabbed row");
    let imported: i64 = sqlx::query_scalar(EH_SQL)
        .bind(episode_id)
        .bind("imported")
        .bind("Ep1 Release")
        .fetch_one(pool.write())
        .await
        .expect("imported row");

    // Apply 0056 — adds `grab_id` and runs the one-time backfill.
    run(&pool).await.expect("0056 applies");

    assert_eq!(
        Some(newest),
        grab_id_of(&pool, matched).await,
        "a grabbed row links to the newest grab sharing its release title",
    );
    assert_eq!(
        None,
        grab_id_of(&pool, unmatched).await,
        "a grabbed row with no matching grab stays unlinked and re-opens",
    );
    assert_eq!(
        None,
        grab_id_of(&pool, imported).await,
        "a non-grabbed row is never linked",
    );
    pool.close().await;
}

#[tokio::test]
async fn migration_0056_grandfathers_pre_existing_grabs_as_imported() {
    // Every grab made before the lifecycle existed is status='grabbed' (the
    // old code never flipped it). 0056 must grandfather them terminal so the
    // reconciler never sweeps the pre-existing library, and their episodes
    // must un-freeze (the derived "still waiting" read excludes a grab that
    // is no longer 'grabbed').
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    // Seed at the pre-0056 schema: episode_history has no `grab_id` column yet.
    apply_through_version(&pool, 55).await;
    let (series_id, _season_id, episode_id) = seed_series(&pool).await;

    let legacy_grab: i64 = sqlx::query_scalar(
        "INSERT INTO grab_history
                 (release_id, title, download_client, target_kind, target_id, status, grabbed_at)
             VALUES ('rid-legacy', 'Legacy Release', 1, 'series', ?1, 'grabbed', 100)
             RETURNING id",
    )
    .bind(series_id)
    .fetch_one(pool.write())
    .await
    .expect("legacy grab");
    sqlx::query(
        "INSERT INTO episode_history (episode_id, kind, release_title, created_at)
             VALUES (?1, 'grabbed', 'Legacy Release', 1)",
    )
    .bind(episode_id)
    .execute(pool.write())
    .await
    .expect("legacy grabbed history");

    // Apply 0056 — links the grab_id then grandfathers the grab terminal.
    run(&pool).await.expect("0056 applies");

    let status: String = sqlx::query_scalar("SELECT status FROM grab_history WHERE id = ?1")
        .bind(legacy_grab)
        .fetch_one(pool.read())
        .await
        .expect("grab status");
    assert_eq!(
        "imported", status,
        "a pre-existing 'grabbed' grab is grandfathered to 'imported'",
    );

    // The `open_grabbed_episode_ids` shape (raw SQL):
    // an episode is still frozen only if its grabbed history row links to a
    // grab that is STILL 'grabbed'. After grandfathering, none are.
    let still_frozen: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT eh.episode_id)
             FROM episode_history eh
             JOIN episodes e ON e.id = eh.episode_id
             JOIN grab_history gh ON gh.id = eh.grab_id
             WHERE e.series_id = ?1 AND eh.kind = 'grabbed' AND gh.status = 'grabbed'",
    )
    .bind(series_id)
    .fetch_one(pool.read())
    .await
    .expect("open-grabbed count");
    assert_eq!(
        0, still_frozen,
        "a legacy grab's episodes un-freeze once the grab is grandfathered terminal",
    );
    pool.close().await;
}

const PRE_MATCHER_VERSION: i64 = 78;

// The reason the music import loop writes on an unmatched blocklist entry.
const UNMATCHED_REASON: &str = "completed download matched no track of its album";

async fn pre_matcher_version_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    apply_through_version(&pool, PRE_MATCHER_VERSION).await;
    sqlx::query(
        "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, status, grabbed_at)
             VALUES ('rid-imported', 'Imported', 1, 'hash-imported', 'imported', 1),
                    ('rid-unmatched', 'Unmatched', 1, 'hash-unmatched', 'failed', 2)",
    )
    .execute(pool.write())
    .await
    .expect("seed grabs");
    sqlx::query(
        "INSERT INTO download_blocklist (release_id, title, reason, blocklisted_at)
             VALUES ('rid-unmatched', 'Unmatched', ?1, 3),
                    ('rid-stalled', 'Stalled', 'stalled past the TTL', 4),
                    ('rid-deleted', 'Deleted', 'deleted by the operator', 5)",
    )
    .bind(UNMATCHED_REASON)
    .execute(pool.write())
    .await
    .expect("seed blocklist entries");
    pool
}

// Every blocklist entry as `(release_id, reason, matcher_version)`.
async fn blocklist_matcher_versions(pool: &Pool) -> Vec<(String, String, Option<i64>)> {
    sqlx::query_as("SELECT release_id, reason, matcher_version FROM download_blocklist ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("blocklist matcher versions")
}

// Every grab as `(release_id, status, matcher_version)`.
async fn grab_matcher_versions(pool: &Pool) -> Vec<(String, String, Option<i64>)> {
    sqlx::query_as("SELECT release_id, status, matcher_version FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("grab matcher versions")
}

#[tokio::test]
async fn s2_0079_stamps_only_the_unmatched_blocklist_entries_as_older_than_any_matcher() {
    let dir = TempDir::new().expect("tempdir");
    let pool = pre_matcher_version_pool(&dir).await;

    run(&pool).await.expect("0079 applies");

    assert_eq!(
        (
            vec![
                (
                    "rid-unmatched".to_owned(),
                    UNMATCHED_REASON.to_owned(),
                    Some(0)
                ),
                (
                    "rid-stalled".to_owned(),
                    "stalled past the TTL".to_owned(),
                    None
                ),
                (
                    "rid-deleted".to_owned(),
                    "deleted by the operator".to_owned(),
                    None
                ),
            ],
            vec![
                ("rid-imported".to_owned(), "imported".to_owned(), None),
                ("rid-unmatched".to_owned(), "failed".to_owned(), None),
            ],
        ),
        (
            blocklist_matcher_versions(&pool).await,
            grab_matcher_versions(&pool).await,
        ),
        "the unmatched entry reads as judged by matcher 0, every other entry and every \
             grab carries no matcher verdict, and no row is lost",
    );
    pool.close().await;
}

const PRE_WAITING_AND_RETRY_VERSION: i64 = 93;

#[tokio::test]
async fn s2_0094_adds_two_nullable_grab_columns_null_on_every_grab() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_WAITING_AND_RETRY_VERSION).await;
    seed_waiting_grabs(&pool).await;
    let before = waiting_grab_rows(&pool).await;

    run(&pool).await.expect("0094 applies");

    assert_eq!(
        (
            vec![
                ("last_waiting_at".to_owned(), "INTEGER".to_owned(), 0),
                ("timeout_retry_at".to_owned(), "INTEGER".to_owned(), 0),
            ],
            before.clone(),
            vec![(None, None); before.len()],
        ),
        (
            waiting_and_retry_columns(&pool).await,
            waiting_grab_rows(&pool).await,
            waiting_and_retry_values(&pool).await,
        ),
        "0094 adds two nullable INTEGER grab_history columns, NULL on every grab, and keeps \
             every grab with its progress stamp",
    );
    pool.close().await;
}

async fn seed_waiting_grabs(pool: &Pool) {
    sqlx::query(
        "INSERT INTO grab_history
                 (release_id, title, download_client, external_id, status, grabbed_at,
                  last_progress_at)
             VALUES ('rid-open', 'Artist - Album', 1, 'slsk://peer/Album', 'grabbed', 1, 5),
                    ('rid-done', 'Artist - Other', 1, 'slsk://peer/Other', 'failed', 2, NULL)",
    )
    .execute(pool.write())
    .await
    .expect("two grabs are seeded");
}

async fn waiting_grab_rows(pool: &Pool) -> Vec<(i64, String, String, Option<i64>)> {
    sqlx::query_as("SELECT id, release_id, status, last_progress_at FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the grabs read")
}

async fn waiting_and_retry_values(pool: &Pool) -> Vec<(Option<i64>, Option<i64>)> {
    sqlx::query_as("SELECT last_waiting_at, timeout_retry_at FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the waiting and retry columns read")
}

async fn waiting_and_retry_columns(pool: &Pool) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT name, type, \"notnull\" FROM pragma_table_info('grab_history')
             WHERE name IN ('last_waiting_at', 'timeout_retry_at') ORDER BY cid",
    )
    .fetch_all(pool.read())
    .await
    .expect("pragma_table_info reads the grab_history columns")
}

const PRE_BLOCKLIST_KIND_VERSION: i64 = 95;

// The entries 0096 sorts, one per reason a writer has left: a stall, a
// transfer error, a vanished download (v0.14.0) and a twice-refused copy
// (kept through a soft rollback) are temporary, a matcher's refusal stays
// the matcher's, an operator's delete, a wrong-content verdict and a reason
// no writer is known to write are permanent.
async fn blocklist_kind_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_BLOCKLIST_KIND_VERSION).await;
    sqlx::query(
        "INSERT INTO download_blocklist (release_id, reason, blocklisted_at, matcher_version)
             VALUES ('rid-stalled', 'stalled: no download progress within the stall TTL', 1, NULL),
                    ('rid-errored', 'download client reported an error: unregistered torrent', 2, NULL),
                    ('rid-batch', 'a file in the album batch failed to transfer', 3, NULL),
                    ('rid-partly', '2 of 12 files did not transfer: 1 rejected by the peer, 1 timed out', 4, NULL),
                    ('rid-none', 'no file transferred: 12 still waiting in the peer''s queue', 5, NULL),
                    ('rid-vanished', 'download vanished from the client before completing', 6, NULL),
                    ('rid-refused', 'grab refused twice: the soulseek peer did not answer the folder listing', 7, NULL),
                    ('rid-unmatched', 'completed download matched no track of its album', 8, 3),
                    ('rid-operator', 'deleted by operator', 9, NULL),
                    ('rid-wrong-show', 'completed download matched no wanted episode in the library', 10, NULL),
                    ('rid-unknown', 'a reason no writer is known to write', 11, NULL)",
    )
    .execute(pool.write())
    .await
    .expect("the blocklist entries are seeded");
    pool
}

async fn blocklist_kinds(pool: &Pool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT release_id, kind FROM download_blocklist ORDER BY blocklisted_at")
        .fetch_all(pool.read())
        .await
        .expect("every entry has a kind")
}

fn sorted_kinds() -> Vec<(String, String)> {
    [
        ("rid-stalled", "temporary"),
        ("rid-errored", "temporary"),
        ("rid-batch", "temporary"),
        ("rid-partly", "temporary"),
        ("rid-none", "temporary"),
        ("rid-vanished", "temporary"),
        ("rid-refused", "temporary"),
        ("rid-unmatched", "matcher"),
        ("rid-operator", "permanent"),
        ("rid-wrong-show", "permanent"),
        ("rid-unknown", "permanent"),
    ]
    .map(|(release_id, kind)| (release_id.to_owned(), kind.to_owned()))
    .to_vec()
}

#[tokio::test]
async fn s2_0096_sorts_every_blocklist_entry_into_its_kind() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = blocklist_kind_pool(&dir).await;

    run(&pool).await.expect("0096 applies");

    assert_eq!(
        sorted_kinds(),
        blocklist_kinds(&pool).await,
        "each entry is sorted into the kind its reason stands for",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0096_records_refusals_with_their_target_and_checks_the_kind() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = blocklist_kind_pool(&dir).await;
    apply_through_version(&pool, PRE_BLOCKLIST_KIND_VERSION + 1).await;

    let refusals = sqlx::query(
        "INSERT INTO grab_refusal (release_id, target_kind, target_id, reason, refused_at)
             VALUES ('rid-a', 'album', 7, 'the peer folder holds no audio files to enqueue', 1),
                    ('rid-b', NULL, NULL, 'NZBGet refused the NZB: it is empty or it is not an NZB', 2)",
    )
    .execute(pool.write())
    .await
    .map(|done| done.rows_affected());
    let bad_kind = sqlx::query("UPDATE download_blocklist SET kind = 'forever'")
        .execute(pool.write())
        .await
        .is_err();

    assert_eq!(
        (Ok(2), true),
        (refusals.map_err(|err| err.to_string()), bad_kind),
        "a refusal records its target or none, and a kind outside the three is refused",
    );
    pool.close().await;
}

const PRE_GRAB_FINISHED_VERSION: i64 = 97;

async fn grab_finished_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_GRAB_FINISHED_VERSION).await;
    sqlx::query(
        "INSERT INTO grab_history
                 (id, release_id, title, download_client, status, grabbed_at, failure_reason)
             VALUES (1, 'rid-1', 'Imported.Release', 1, 'imported', 1000, NULL),
                    (2, 'rid-2', 'Failed.Release', 1, 'failed', 2000, 'stalled'),
                    (3, 'rid-3', 'Open.Release', 1, 'grabbed', 3000, NULL),
                    (4, 'rid-4', 'Deleted.Title.Release', 1, 'failed', 4000,
                     'its library title was deleted')",
    )
    .execute(pool.write())
    .await
    .expect("the grabs are seeded");
    pool
}

#[tokio::test]
async fn s2_grab_finished_dates_every_ended_grab_at_its_grab_time() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = grab_finished_pool(&dir).await;

    run(&pool)
        .await
        .expect("the grab-finished migration applies");
    let finished: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, finished_at FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("every grab has a finished_at");

    assert_eq!(
        vec![(1, Some(1000)), (2, Some(2000)), (3, None), (4, None)],
        finished,
        "an imported or failed grab that predates the column ends at its grab time; \
             an open grab and one retired for its title's delete have no end",
    );
    pool.close().await;
}

const PRE_GRAB_INDEXER_ID_VERSION: i64 = 106;

async fn grab_indexer_pool(dir: &TempDir) -> Pool {
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_GRAB_INDEXER_ID_VERSION).await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (7, 'The Pirate Bay', 'the_pirate_bay', 'https://thepiratebay.org/',
                     '[\"2040\"]', 1, 10, 1),
                    (8, 'Mirror', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 20, 2),
                    (9, 'Mirror', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 30, 3)",
    )
    .execute(pool.write())
    .await
    .expect("the indexers are seeded");
    sqlx::query(
        "INSERT INTO grab_history (release_id, title, indexer, download_client, status, grabbed_at)
             VALUES ('r1', 'Heat', 'The Pirate Bay', 1, 'imported', 10),
                    ('r2', 'Ronin', 'Mirror', 1, 'imported', 11),
                    ('r3', 'Thief', 'MixtapeTorrent', 1, 'failed', 12),
                    ('r4', 'Collateral', NULL, 1, 'imported', 13)",
    )
    .execute(pool.write())
    .await
    .expect("the grabs are seeded");
    pool
}

async fn grab_indexer_rows(pool: &Pool) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as("SELECT release_id, indexer, status FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the grabs read")
}

#[tokio::test]
async fn s2_0107_records_a_grabs_indexer_when_one_indexer_carries_its_label() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = grab_indexer_pool(&dir).await;

    run(&pool).await.expect("0107 applies");
    let recorded: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the indexer ids read");
    sqlx::query("DELETE FROM indexers WHERE id = 7")
        .execute(pool.write())
        .await
        .expect("an indexer is deleted");
    let after_delete: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
            .fetch_all(pool.read())
            .await
            .expect("the indexer ids read");

    assert_eq!(
        (vec![Some(7), None, None, None], vec![None; 4]),
        (recorded, after_delete),
        "only the grab whose label one indexer carries records that indexer, and \
             deleting the indexer clears it",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0107_soft_rollback_restores_the_0106_schema_and_keeps_every_grab() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = grab_indexer_pool(&dir).await;
    let pre_indexer_id_schema = schema_objects(&pool).await;
    let grabs = grab_indexer_rows(&pool).await;
    run(&pool).await.expect("0107 and 0108 apply");

    run_soft_rollback(&pool, &soft_rollback_through(107)).await;
    let rolled_back = (
        applied_versions(&pool).await,
        schema_objects(&pool).await,
        grab_indexer_rows(&pool).await,
    );
    run(&pool).await.expect("0107 and 0108 apply again");

    assert_eq!(
        (
            (1..=PRE_GRAB_INDEXER_ID_VERSION).collect::<Vec<_>>(),
            pre_indexer_id_schema,
            grabs,
        ),
        rolled_back,
        "the rollback leaves versions 1 to 106, exactly the 0106 schema and every grab",
    );
    pool.close().await;
}

const PRE_RETRY_AT_ONCE_VERSION: i64 = 126;

const SEED_AN_OPEN_AND_A_FAILED_GRAB: [&str; 1] = [
    "INSERT INTO grab_history (id, release_id, title, download_client, status, grabbed_at,
                                   finished_at, failure_reason)
         VALUES (1, 'rid-open', 'Open', 1, 'grabbed', 1, NULL, NULL),
                (2, 'rid-failed', 'Failed', 1, 'failed', 1, 2, 'Aborted, cannot be completed')",
];

async fn retries_at_once(pool: &Pool) -> Vec<(i64, i64)> {
    sqlx::query_as("SELECT id, retry_at_once FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the grabs read")
}

#[tokio::test]
async fn s2_0127_starts_every_grab_asking_for_no_retry_and_takes_only_a_yes_or_no() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_RETRY_AT_ONCE_VERSION).await;
    seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;

    run(&pool).await.expect("0127 applies");
    let third_value = sqlx::query("UPDATE grab_history SET retry_at_once = 2")
        .execute(pool.write())
        .await;

    assert_eq!(
        (vec![(1, 0), (2, 0)], true),
        (retries_at_once(&pool).await, third_value.is_err()),
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0127_soft_rollback_keeps_every_grab_and_drops_what_it_asked() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_RETRY_AT_ONCE_VERSION).await;
    let pre_retry_schema = schema_objects(&pool).await;
    seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;
    run(&pool).await.expect("0127 applies");
    sqlx::query("UPDATE grab_history SET retry_at_once = 1 WHERE id = 2")
        .execute(pool.write())
        .await
        .expect("the failed grab asks for a retry");

    run_soft_rollback(&pool, &soft_rollback_through(127)).await;
    let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
    run(&pool).await.expect("0127 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_RETRY_AT_ONCE_VERSION).collect::<Vec<_>>(),
                pre_retry_schema,
            ),
            vec![(1, 0), (2, 0)],
        ),
        (rolled_back, retries_at_once(&pool).await),
        "the rollback leaves versions 1 to 126, the 0126 schema and both grabs, and after \
             a redeploy neither asks for a retry",
    );
    pool.close().await;
}

const PRE_PICKED_BY_HAND_VERSION: i64 = 131;

async fn picked_by_hand(pool: &Pool) -> Vec<(i64, i64)> {
    sqlx::query_as("SELECT id, picked_by_hand FROM grab_history ORDER BY id")
        .fetch_all(pool.read())
        .await
        .expect("the grabs read")
}

#[tokio::test]
async fn s2_0132_an_older_grab_is_not_picked_by_hand() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_PICKED_BY_HAND_VERSION).await;
    seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;

    run(&pool).await.expect("0132 applies");
    let third_value = sqlx::query("UPDATE grab_history SET picked_by_hand = 2")
        .execute(pool.write())
        .await;
    let an_episode_of_no_pick = sqlx::query("UPDATE grab_history SET picked_episode_id = 1")
        .execute(pool.write())
        .await;

    assert_eq!(
        (vec![(1, 0), (2, 0)], true, true),
        (
            picked_by_hand(&pool).await,
            third_value.is_err(),
            an_episode_of_no_pick.is_err_and(|err| err.to_string().contains("CHECK")),
        ),
        "a grab stored before the upgrade, one still downloading included, keeps the rule it \
             was grabbed under; the mark takes only a yes or a no, and only a pick names an episode",
    );
    pool.close().await;
}

#[tokio::test]
async fn s2_0132_soft_rollback_keeps_every_grab_and_drops_who_picked_it() {
    let dir = TempDir::new().expect("a temp dir is created");
    let pool = Pool::open(dir.path().join("c.db"))
        .await
        .expect("the database opens");
    apply_through_version(&pool, PRE_PICKED_BY_HAND_VERSION).await;
    let pre_pick_schema = schema_objects(&pool).await;
    seed(&pool, &SEED_AN_OPEN_AND_A_FAILED_GRAB).await;
    run(&pool).await.expect("0132 applies");
    sqlx::query("UPDATE grab_history SET picked_by_hand = 1 WHERE id = 1")
        .execute(pool.write())
        .await
        .expect("the operator picked the open grab");

    run_soft_rollback(&pool, &soft_rollback_through(132)).await;
    let rolled_back = (applied_versions(&pool).await, schema_objects(&pool).await);
    run(&pool).await.expect("0132 applies again");

    assert_eq!(
        (
            (
                (1..=PRE_PICKED_BY_HAND_VERSION).collect::<Vec<_>>(),
                pre_pick_schema,
            ),
            vec![(1, 0), (2, 0)],
        ),
        (rolled_back, picked_by_hand(&pool).await),
        "the rollback leaves versions 1 to 131, the 0131 schema and both grabs, and after a \
             redeploy neither reads as picked",
    );
    pool.close().await;
}
