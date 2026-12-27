//! Storage fault injection for tests.
//!
//! A test that has to prove a persistence read fails *closed* needs that read to
//! actually fail.
//!
//! It lives here, not in the crate under test: handing `apps/ciderd` a `sqlx`
//! dev-dep would make raw SQL the path of least resistance for the next
//! fault-injection test. `cider-test-support` is dev-dependency-only, so this
//! seam never reaches a production build.

use cider_storage::Storage;

/// Drop `table` from `storage`, so every later read against it errors.
///
/// `table` is a `&'static str` — a literal from the caller's own source, never
/// caller-supplied or external input. A DDL identifier cannot be bound as a query
/// parameter, so the name is interpolated; the `'static` bound keeps it a literal.
///
/// # Panics
/// Panics when the `DROP TABLE` fails — a test that cannot arm its own fault has
/// nothing left to assert.
pub async fn drop_table(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE {table}")))
        .execute(storage.pool().write())
        .await
        .expect("the fault-injection DROP TABLE applies");
}

/// Rename `column` of `table` to `to`, so every later statement naming `column`
/// errors while the rest of `table` stays usable.
///
/// The names are `&'static str` for the same reason as [`drop_table`]: a DDL
/// identifier cannot be bound as a parameter, so they are interpolated.
///
/// # Panics
/// Panics when the `ALTER TABLE` fails.
pub async fn rename_column(
    storage: &Storage,
    table: &'static str,
    column: &'static str,
    to: &'static str,
) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE {table} RENAME COLUMN {column} TO {to}"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the fault-injection RENAME COLUMN applies");
}

/// Make every later `INSERT` into `table` fail, until [`clear_insert_fault`].
///
/// `table` is a `&'static str` for the same reason as [`drop_table`]: a DDL
/// identifier cannot be bound as a parameter, so the name is interpolated.
///
/// # Panics
/// Panics when the trigger cannot be created.
pub async fn fail_inserts(storage: &Storage, table: &'static str) {
    arm_insert_fault(storage, table, "").await;
}

/// Make every later `INSERT` into `table` whose `column` equals `value` fail.
///
/// Holds until [`clear_insert_fault`]. Other inserts into `table` still land,
/// which lets a test fail the *n*-th write of a fan-out rather than the first.
///
/// # Panics
/// Panics when the trigger cannot be created.
pub async fn fail_inserts_matching(
    storage: &Storage,
    table: &'static str,
    column: &'static str,
    value: i64,
) {
    arm_insert_fault(storage, table, &format!("WHEN NEW.{column} = {value}")).await;
}

/// Disarm the fault [`fail_inserts`] / [`fail_inserts_matching`] armed on
/// `table`.
///
/// # Panics
/// Panics when the trigger cannot be dropped (including when none is armed).
pub async fn clear_insert_fault(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TRIGGER inject_fault_{table}"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the fault-injection trigger drops");
}

/// Make every later `UPDATE` of `table` fail, for the lifetime of `storage`.
///
/// `table` is a `&'static str` for the same reason as [`drop_table`]: a DDL
/// identifier cannot be bound as a parameter, so the name is interpolated.
///
/// # Panics
/// Panics when the trigger cannot be created.
pub async fn fail_updates(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER inject_update_fault_{table} BEFORE UPDATE ON {table} \
         BEGIN SELECT RAISE(ABORT, 'injected fault'); END"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the fault-injection update trigger applies");
}

/// Make every later `UPDATE` of a `table` row whose `column` equals `value`
/// fail. Updates of other rows still land.
///
/// `table` and `column` are `&'static str` for the same reason as
/// [`drop_table`]: a DDL identifier cannot be bound as a parameter, so the
/// names are interpolated.
///
/// # Panics
/// Panics when the trigger cannot be created.
pub async fn fail_updates_matching(
    storage: &Storage,
    table: &'static str,
    column: &'static str,
    value: i64,
) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER inject_update_fault_{table} BEFORE UPDATE ON {table} \
         WHEN OLD.{column} = {value} \
         BEGIN SELECT RAISE(ABORT, 'injected fault'); END"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the fault-injection trigger applies");
}

/// Make every later `DELETE` from `table` delete nothing and report no row
/// deleted, for the lifetime of `storage`.
///
/// # Panics
/// Panics when the trigger cannot be created.
pub async fn skip_deletes(storage: &Storage, table: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER skip_deletes_{table} BEFORE DELETE ON {table} \
         BEGIN SELECT RAISE(IGNORE); END"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the skip-deletes trigger applies");
}

/// Delete row `id` of `table` with one raw `DELETE`, bypassing the repo's own.
///
/// The repo's title delete first retires the title's open grabs; this one does
/// not. The row's `ON DELETE CASCADE` children still go with it, and the
/// foreign keys clear the title from every grab, blocklist and refusal row
/// naming it.
///
/// `table` is a `&'static str` for the same reason as [`drop_table`].
///
/// # Panics
/// Panics when the `DELETE` fails or removes no row.
pub async fn delete_behind_the_repo(storage: &Storage, table: &'static str, id: i64) {
    let removed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE id = ?1"
    )))
    .bind(id)
    .execute(storage.pool().write())
    .await
    .expect("the raw DELETE applies")
    .rows_affected();
    assert_eq!(1, removed, "the raw DELETE removes the row {table}.{id}");
}

/// Set `column` of row `id` of `table` to `value` with one raw `UPDATE`, for a
/// value no repo changes on its own.
///
/// `table` and `column` are `&'static str`s for the same reason as
/// [`drop_table`].
///
/// # Panics
/// Panics when the `UPDATE` fails or changes no row.
pub async fn set_behind_the_repo(
    storage: &Storage,
    table: &'static str,
    column: &'static str,
    id: i64,
    value: &str,
) {
    let changed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {table} SET {column} = ?2 WHERE id = ?1"
    )))
    .bind(id)
    .bind(value)
    .execute(storage.pool().write())
    .await
    .expect("the raw UPDATE applies")
    .rows_affected();
    assert_eq!(1, changed, "the raw UPDATE changes the row {table}.{id}");
}

/// Set season `id`'s monitored flag alone, leaving its episodes' flags as they
/// are: what a season toggle followed by episode picks leaves behind.
///
/// # Panics
/// Panics when the `UPDATE` fails or changes no row.
pub async fn set_season_flag_alone(storage: &Storage, id: i64, monitored: bool) {
    let changed = sqlx::query("UPDATE seasons SET monitored = ?2 WHERE id = ?1")
        .bind(id)
        .bind(monitored)
        .execute(storage.pool().write())
        .await
        .expect("the raw UPDATE applies")
        .rows_affected();
    assert_eq!(1, changed, "the raw UPDATE changes season {id}");
}

/// Delete row `id` of `table` with foreign-key enforcement off for that one
/// statement, leaving every row that references it dangling.
///
/// Reaches a state no write path can produce under the `RESTRICT` keys (a
/// movie whose quality profile or root folder is gone). Runs on one pooled
/// connection and turns enforcement back on before that connection returns to
/// the pool.
///
/// # Panics
/// Panics when a statement fails or the `DELETE` removes no row.
pub async fn delete_ignoring_foreign_keys(storage: &Storage, table: &'static str, id: i64) {
    let mut conn = storage
        .pool()
        .write()
        .acquire()
        .await
        .expect("a pooled connection");
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *conn)
        .await
        .expect("foreign keys turn off");
    let removed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE id = ?1"
    )))
    .bind(id)
    .execute(&mut *conn)
    .await
    .expect("the unchecked DELETE applies")
    .rows_affected();
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *conn)
        .await
        .expect("foreign keys turn back on");
    assert_eq!(
        1, removed,
        "the unchecked DELETE removes the row {table}.{id}"
    );
}

/// Store an api key for user `user_id` whatever the user's role: a non-admin's
/// key.
///
/// # Panics
/// Panics when the `INSERT` fails.
pub async fn insert_api_key_ignoring_role(
    storage: &Storage,
    user_id: i64,
    key_hash: &str,
    prefix: &str,
    created_at: i64,
) {
    sqlx::query(
        "INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
         VALUES (?1, 'k', ?2, ?3, ?4)",
    )
    .bind(user_id)
    .bind(key_hash)
    .bind(prefix)
    .bind(created_at)
    .execute(storage.pool().write())
    .await
    .expect("the raw INSERT applies");
}

/// Clear album `album_id`'s `tracks_refreshed_at` stamp.
///
/// # Panics
/// Panics unless exactly one album is updated.
pub async fn clear_tracks_refreshed(storage: &Storage, album_id: i64) {
    let updated = sqlx::query("UPDATE albums SET tracks_refreshed_at = NULL WHERE id = ?1")
        .bind(album_id)
        .execute(storage.pool().write())
        .await
        .expect("the album's track-refresh stamp is cleared")
        .rows_affected();
    assert_eq!(1, updated, "exactly one album carries id {album_id}");
}

async fn arm_insert_fault(storage: &Storage, table: &'static str, when: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER inject_fault_{table} BEFORE INSERT ON {table} {when} \
         BEGIN SELECT RAISE(ABORT, 'injected fault'); END"
    )))
    .execute(storage.pool().write())
    .await
    .expect("the fault-injection trigger applies");
}
