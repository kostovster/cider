use std::future::Future;
use std::path::Path;
use std::pin::{Pin, pin};
use std::process::Command;
use std::task::Poll;

use sqlx::{AssertSqlSafe, Sqlite, SqliteConnection, Transaction};
use tempfile::TempDir;

use crate::error::StorageError;

use super::Pool;

const SQLITE_READONLY: &str = "8";

#[tokio::test]
async fn open_creates_parent_dirs() {
    let dir = TempDir::new().expect("tempdir");
    let nested = dir.path().join("nested").join("deeper").join("cider.db");
    let pool = Pool::open(&nested).await.expect("open nested");
    pool.ping().await.expect("ping");
    assert!(nested.exists());
    pool.close().await;
}

#[tokio::test]
async fn the_writer_holds_one_connection_and_the_reader_is_a_separate_pool() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    let mut held = pool
        .write()
        .acquire()
        .await
        .expect("the writer's connection");
    mark(&mut held).await;

    let mut second = pin!(pool.write().acquire());
    let waits = poll_once(second.as_mut()).await.is_pending();
    let read: i64 = sqlx::query_scalar("SELECT 1")
        .fetch_one(pool.read())
        .await
        .expect("the reader answers while the writer is held");
    let still_waits = poll_once(second.as_mut()).await.is_pending();
    drop(held);
    let mut second = second.await.expect("the writer once it is released");
    let reused = is_marked(&mut second).await;

    assert_eq!(
        (true, 1, true, true),
        (waits, read, still_waits, reused),
        "a second writer waits while the first is held, the reader answers meanwhile, \
         and the second gets the first's connection once it is released",
    );
    drop(second);
    pool.close().await;
}

#[tokio::test]
async fn a_write_through_the_reader_is_refused() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    sqlx::query("CREATE TABLE note (body TEXT NOT NULL)")
        .execute(pool.write())
        .await
        .expect("create through the writer");

    let refused = sqlx::query("INSERT INTO note (body) VALUES ('through the reader')")
        .execute(pool.read())
        .await;
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM note")
        .fetch_one(pool.read())
        .await
        .expect("count");

    match refused {
        Err(sqlx::Error::Database(error)) => {
            assert_eq!(
                Some(SQLITE_READONLY),
                error.code().as_deref(),
                "the reader refuses the insert as a read-only database",
            );
        }
        other => panic!("the reader accepted a write: {other:?}"),
    }
    assert_eq!(0, stored, "the refused insert leaves the table empty");
    pool.close().await;
}

#[tokio::test]
async fn two_read_then_write_units_on_the_writer_both_commit() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    sqlx::query("CREATE TABLE counter (n INTEGER NOT NULL)")
        .execute(pool.write())
        .await
        .expect("create");
    sqlx::query("INSERT INTO counter (n) VALUES (0)")
        .execute(pool.write())
        .await
        .expect("seed");
    let mut first = pool.write().begin().await.expect("begin the first unit");
    mark(&mut first).await;
    let seen: i64 = sqlx::query_scalar("SELECT n FROM counter")
        .fetch_one(&mut *first)
        .await
        .expect("the first unit reads");

    let mut second = pin!(read_then_increment(pool.clone()));
    let second_waits = poll_once(second.as_mut()).await.is_pending();
    let first_outcome = match increment(&mut first, seen).await {
        Ok(()) => first.commit().await,
        Err(error) => Err(error),
    };
    let second_outcome = second.await;
    let total: i64 = sqlx::query_scalar("SELECT n FROM counter")
        .fetch_one(pool.read())
        .await
        .expect("read the total");

    assert!(
        first_outcome.is_ok() && matches!(second_outcome, Ok(true)),
        "the second unit waits for the first and runs on its connection: \
         first {first_outcome:?}, second {second_outcome:?}",
    );
    assert_eq!(
        (true, 2),
        (second_waits, total),
        "the second unit waited for the writer, and both increments landed",
    );
    pool.close().await;
}

async fn read_then_increment(pool: Pool) -> Result<bool, sqlx::Error> {
    let mut unit = pool.write().begin().await?;
    let on_the_marked_connection = is_marked(&mut unit).await;
    let seen: i64 = sqlx::query_scalar("SELECT n FROM counter")
        .fetch_one(&mut *unit)
        .await?;
    increment(&mut unit, seen).await?;
    unit.commit().await.map(|()| on_the_marked_connection)
}

// A temporary table lives on one connection only, so it names that connection.
async fn mark(conn: &mut SqliteConnection) {
    sqlx::query("CREATE TEMP TABLE marked (x INTEGER)")
        .execute(conn)
        .await
        .expect("mark the connection");
}

async fn is_marked(conn: &mut SqliteConnection) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sqlite_temp_master WHERE name = 'marked')")
        .fetch_one(conn)
        .await
        .expect("look for the mark")
}

async fn poll_once<F>(mut unit: Pin<&mut F>) -> Poll<F::Output>
where
    F: Future,
{
    std::future::poll_fn(|cx| Poll::Ready(unit.as_mut().poll(cx))).await
}

async fn increment(unit: &mut Transaction<'static, Sqlite>, seen: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE counter SET n = ?1")
        .bind(seen + 1)
        .execute(&mut **unit)
        .await
        .map(|_updated| ())
}

#[tokio::test]
async fn a_commit_made_durable_is_in_the_database_or_its_wal() {
    let dir = TempDir::new().expect("tempdir");
    let pool = notes_at(&dir.path().join("c.db")).await;

    note(&pool, "in the wal").await;
    pool.make_commits_durable().await.expect("durable");

    assert_eq!(vec!["in the wal"], on_disk(dir.path()).await);

    // The next write starts the WAL over, on top of the first note.
    checkpoint(&pool, "RESTART").await;
    note(&pool, "in the wal started over").await;
    pool.make_commits_durable().await.expect("durable");

    assert_eq!(
        vec!["in the wal", "in the wal started over"],
        on_disk(dir.path()).await,
        "the first note is in the database, the second in the WAL",
    );
    pool.close().await;
}

#[tokio::test]
async fn commits_are_made_durable_while_a_reader_holds_an_old_snapshot() {
    let dir = TempDir::new().expect("tempdir");
    let pool = notes_at(&dir.path().join("c.db")).await;
    note(&pool, "first").await;
    let mut reader = pool.read().begin().await.expect("a read begins");
    let seen = notes(&mut reader).await;
    note(&pool, "second").await;
    // It copies no further than the reader sees, so the WAL is not started over.
    checkpoint(&pool, "PASSIVE").await;

    pool.make_commits_durable().await.expect("durable");

    assert_eq!(vec!["first", "second"], on_disk(dir.path()).await);
    assert_eq!(
        seen,
        notes(&mut reader).await,
        "the reader's snapshot stays"
    );
    reader.commit().await.expect("the read ends");
    note(&pool, "third").await;
    assert_eq!(
        vec!["first", "second", "third"],
        on_disk(dir.path()).await,
        "the pool writes on",
    );
    pool.close().await;
}

#[tokio::test]
async fn commits_are_durable_once_the_last_connection_deleted_the_wal() {
    let dir = TempDir::new().expect("tempdir");
    let pool = notes_at(&dir.path().join("c.db")).await;
    note(&pool, "kept").await;
    pool.close().await;
    assert!(
        !dir.path().join("c.db-wal").exists(),
        "the last connection took the WAL with it",
    );

    pool.make_commits_durable().await.expect("durable");

    assert_eq!(vec!["kept"], on_disk(dir.path()).await);
}

#[tokio::test]
async fn a_disk_that_refuses_the_sync_of_a_symlinked_database_s_wal_is_an_error() {
    let dir = TempDir::new().expect("tempdir");
    let database = dir.path().join("real/c.db");
    notes_at(&database).await.close().await;
    let link = dir.path().join("link.db");
    std::os::unix::fs::symlink(&database, &link).expect("a symlink");
    let pool = Pool::open(&link).await.expect("open");
    note(&pool, "committed").await;
    // SQLite goes on with the file it has open; a device opens, but no sync of
    // it succeeds.
    let wal = dir.path().join("real/c.db-wal");
    std::fs::remove_file(&wal).expect("the WAL loses its name");
    std::os::unix::fs::symlink("/dev/null", &wal).expect("a symlink");

    let refused = pool.make_commits_durable().await;

    assert!(
        matches!(&refused, Err(StorageError::MakeDurable { path, .. }) if path.ends_with("real/c.db-wal")),
        "{refused:?}",
    );
}

async fn notes_at(path: &Path) -> Pool {
    let pool = Pool::open(path).await.expect("open");
    sqlx::query("CREATE TABLE note (body TEXT NOT NULL)")
        .execute(pool.write())
        .await
        .expect("create");
    pool
}

async fn note(pool: &Pool, body: &str) {
    sqlx::query("INSERT INTO note (body) VALUES (?1)")
        .bind(body)
        .execute(pool.write())
        .await
        .expect("the note is committed");
}

async fn notes(connection: &mut SqliteConnection) -> Vec<String> {
    sqlx::query_scalar("SELECT body FROM note ORDER BY rowid")
        .fetch_all(connection)
        .await
        .expect("the notes")
}

async fn checkpoint(pool: &Pool, mode: &str) {
    let busy: i64 = sqlx::query_scalar(AssertSqlSafe(format!("PRAGMA wal_checkpoint({mode})")))
        .fetch_one(pool.write())
        .await
        .expect("a checkpoint");
    assert_eq!(0, busy, "nothing kept the checkpoint from its work");
}

// The notes the database file and its WAL hold as they lie in `folder`, which is
// all a power cut leaves. Another process copies them: closing the database here
// would drop the locks SQLite holds on it.
async fn on_disk(folder: &Path) -> Vec<String> {
    let left = TempDir::new().expect("tempdir");
    for name in ["c.db", "c.db-wal"] {
        if folder.join(name).exists() {
            let copied = Command::new("cp")
                .arg(folder.join(name))
                .arg(left.path())
                .status()
                .expect("cp runs");
            assert!(copied.success(), "{name} is copied");
        }
    }
    let pool = Pool::open(left.path().join("c.db")).await.expect("open");
    let mut connection = pool.read().acquire().await.expect("a connection");
    notes(&mut connection).await
}

#[tokio::test]
async fn ping_after_close_returns_query_error() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    pool.close().await;
    let result = pool.ping().await;
    assert!(result.is_err(), "ping must fail after close");
}
