//! SQLite connection pools: a query-only reader and a one-connection writer.

use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::sqlite::{
    SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{ConnectOptions as _, Connection as _, Sqlite, SqlitePool, Transaction};

use crate::error::StorageError;

const MAX_READER_CONNECTIONS: u32 = 8;
// Writes queue for this one connection, so no write meets another's lock.
const WRITER_CONNECTIONS: u32 = 1;
const BUSY_TIMEOUT_MS: u64 = 5_000;
const MIB: u64 = 1024 * 1024;
const MMAP_SIZE_BYTES: u64 = 256 * MIB;
// Slow-statement log threshold — anything taking longer than this is logged at `warn` via sqlx's instrumentation.
const SLOW_STATEMENT_MS: u64 = 500;
const PRAGMA_TEMP_STORE: &str = "temp_store";
const PRAGMA_TEMP_STORE_VALUE: &str = "MEMORY";
const PRAGMA_MMAP_SIZE: &str = "mmap_size";
const PRAGMA_QUERY_ONLY: &str = "query_only";
const PRAGMA_ON: &str = "ON";
const PING_QUERY: &str = "SELECT 1";
const BEGIN_IMMEDIATE: &str = "BEGIN IMMEDIATE";
const COPY_INTO: &str = "VACUUM INTO ?1";
const WAL_SUFFIX: &str = "-wal";

/// The database's two pools: a query-only reader and a one-connection writer.
#[derive(Clone, Debug)]
pub struct Pool {
    reader: SqlitePool,
    writer: SqlitePool,
}

impl Pool {
    /// Open (or create) the SQLite database at `path`, creating its parent
    /// directory if missing.
    ///
    /// # Errors
    /// Returns [`StorageError::PoolInit`] when the directory or database
    /// cannot be opened, or when a PRAGMA is rejected by the engine.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageError::PoolInit(format!("mkdir {}: {e}", parent.display())))?;
        }
        // `auto_vacuum` takes the write lock, so only the writer sets it; the
        // journal mode is stored in the database file, so the reader inherits it.
        let writer_opts = connection_options(path_ref)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .auto_vacuum(SqliteAutoVacuum::Incremental);
        let writer = connect(path_ref, WRITER_CONNECTIONS, writer_opts).await?;
        let reader_opts = connection_options(path_ref).pragma(PRAGMA_QUERY_ONLY, PRAGMA_ON);
        let reader = connect(path_ref, MAX_READER_CONNECTIONS, reader_opts).await?;
        Ok(Self { reader, writer })
    }

    /// The reader pool. Its connections are query-only: a write through it fails.
    #[must_use]
    pub const fn read(&self) -> &SqlitePool {
        &self.reader
    }

    /// The writer pool: one connection, which every write waits its turn for.
    #[must_use]
    pub const fn write(&self) -> &SqlitePool {
        &self.writer
    }

    /// Begin a write transaction on the writer that holds SQLite's write lock
    /// from its `BEGIN`. Dropping it uncommitted rolls it back.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the writer cannot be acquired or the
    /// `BEGIN` fails.
    pub(crate) async fn begin_immediate(
        &self,
    ) -> Result<Transaction<'static, Sqlite>, StorageError> {
        self.writer
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(StorageError::from)
    }

    pub async fn close(&self) {
        self.reader.close().await;
        self.writer.close().await;
    }

    /// Liveness probe — `SELECT 1`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the probe round-trip fails.
    pub async fn ping(&self) -> Result<(), StorageError> {
        sqlx::query_scalar::<_, i64>(PING_QUERY)
            .fetch_one(&self.reader)
            .await?;
        Ok(())
    }
}

// The database at `from` as last committed, in the new file `to`. Nothing
// changes beside `from`, and a writer may hold its lock meanwhile.
pub(crate) async fn copy(from: &Path, to: &Path) -> Result<(), StorageError> {
    let cannot_open =
        |err: &dyn Display| StorageError::PoolInit(format!("open {}: {err}", from.display()));
    // SQLite keeps the WAL of a symlinked database beside the file it names.
    let file = std::fs::canonicalize(from).map_err(|err| cannot_open(&err))?;
    // With no WAL beside it the database is at rest, and a plain read-only
    // connection would leave a WAL and its index there.
    let at_rest = !wal_of(&file)
        .try_exists()
        .map_err(|err| cannot_open(&err))?;
    let mut connection = connection_options(&file)
        .read_only(true)
        .immutable(at_rest)
        .connect()
        .await
        .map_err(|err| cannot_open(&err))?;
    sqlx::query(COPY_INTO)
        .bind(to.display().to_string())
        .execute(&mut connection)
        .await?;
    connection.close().await.map_err(StorageError::from)
}

fn wal_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(WAL_SUFFIX);
    PathBuf::from(name)
}

fn connection_options(path: &Path) -> SqliteConnectOptions {
    // The typed builder, not a `sqlite://<url>`: an operator-supplied path
    // containing `?` or `#` would otherwise be reinterpreted as URL query or
    // fragment by sqlx's parser.
    SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
        .pragma(PRAGMA_TEMP_STORE, PRAGMA_TEMP_STORE_VALUE)
        .pragma(PRAGMA_MMAP_SIZE, MMAP_SIZE_BYTES.to_string())
        // Statement-level logging at Debug (not Trace) so a `RUST_LOG=trace`
        // debug session does not log bound parameter values, which may
        // contain secrets.
        .log_statements(tracing::log::LevelFilter::Debug)
        .log_slow_statements(
            tracing::log::LevelFilter::Warn,
            Duration::from_millis(SLOW_STATEMENT_MS),
        )
}

async fn connect(
    path: &Path,
    max_connections: u32,
    options: SqliteConnectOptions,
) -> Result<SqlitePool, StorageError> {
    SqlitePoolOptions::new()
        .max_connections(max_connections)
        .connect_with(options)
        .await
        .map_err(|e| StorageError::PoolInit(format!("connect {}: {e}", path.display())))
}

#[cfg(test)]
pub(crate) mod contention {
    #![allow(clippy::expect_used, clippy::panic)]

    use std::future::Future;
    use std::time::Duration;

    use sqlx::{Sqlite, Transaction};

    use crate::error::StorageError;

    use super::{BUSY_TIMEOUT_MS, Pool};

    // A unit that does not wait for the writer finishes within milliseconds.
    // sqlx runs each statement on its connection's own thread, which a paused
    // tokio clock does not wait for, so this window is real time.
    const HOLD_WINDOW: Duration = Duration::from_millis(BUSY_TIMEOUT_MS / 5);

    // Writes made through `holder` stay unseen by the unit until it commits.
    pub struct HeldWriteLock {
        pub holder: Transaction<'static, Sqlite>,
    }

    impl HeldWriteLock {
        pub async fn run<T, F>(self, unit: F) -> T
        where
            F: Future<Output = Result<T, StorageError>>,
        {
            let mut unit = std::pin::pin!(unit);
            if let Ok(finished) = tokio::time::timeout(HOLD_WINDOW, unit.as_mut()).await {
                panic!(
                    "the unit finished while the writer was held instead of waiting for it: {:?}",
                    finished.err(),
                );
            }
            self.holder.commit().await.expect("release the writer");
            unit.await
                .expect("the unit completes once the writer is released")
        }

        #[cfg(feature = "auth")]
        pub async fn answer_without_the_writer<F>(self, unit: F) -> F::Output
        where
            F: Future,
        {
            let answered = tokio::time::timeout(HOLD_WINDOW, unit).await;
            self.holder.commit().await.expect("release the writer");
            answered.expect("the unit answers while the writer is held, without waiting for it")
        }
    }

    pub async fn hold_write_lock(pool: &Pool) -> HeldWriteLock {
        let holder = pool.begin_immediate().await.expect("hold the writer");
        HeldWriteLock { holder }
    }

    pub async fn run_against_a_held_write_lock<T, F>(pool: &Pool, unit: F) -> T
    where
        F: Future<Output = Result<T, StorageError>>,
    {
        hold_write_lock(pool).await.run(unit).await
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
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

    async fn increment(
        unit: &mut Transaction<'static, Sqlite>,
        seen: i64,
    ) -> Result<(), sqlx::Error> {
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
}
