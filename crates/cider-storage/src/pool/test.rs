use std::future::Future;
use std::pin::{Pin, pin};
use std::task::Poll;

use sqlx::{Sqlite, SqliteConnection, Transaction};
use tempfile::TempDir;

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
async fn ping_after_close_returns_query_error() {
    let dir = TempDir::new().expect("tempdir");
    let pool = Pool::open(dir.path().join("c.db")).await.expect("open");
    pool.close().await;
    let result = pool.ping().await;
    assert!(result.is_err(), "ping must fail after close");
}
