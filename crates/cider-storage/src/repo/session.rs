//! Server-side session persistence.

use std::fmt;

#[cfg(feature = "auth")]
use cider_common::auth::LAST_USE_RESOLUTION_SECS;
use cider_common::config::SECRET_DISPLAY;
use sqlx::{FromRow, SqliteExecutor};

use crate::error::StorageError;
use crate::pool::Pool;

/// A row of the `sessions` table. Pure DTO — public fields per the DTO
/// exception to *Encapsulate struct data*. `Debug` redacts the `id` and the
/// `csrf_token`.
#[derive(Clone, PartialEq, Eq, FromRow)]
pub struct SessionRecord {
    /// Opaque session id (the cookie value).
    pub id: String,
    /// Owning user id.
    pub user_id: i64,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last activity time, Unix seconds.
    pub last_seen_at: i64,
    /// Absolute expiry, Unix seconds.
    pub expires_at: i64,
    /// CSRF token bound to this session.
    pub csrf_token: String,
    /// Originating user agent, if captured.
    pub user_agent: Option<String>,
    /// Originating IP, if captured.
    pub ip: Option<String>,
}

impl fmt::Debug for SessionRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRecord")
            .field("id", &SECRET_DISPLAY)
            .field("user_id", &self.user_id)
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("expires_at", &self.expires_at)
            .field("csrf_token", &SECRET_DISPLAY)
            .field("user_agent", &self.user_agent)
            .field("ip", &self.ip)
            .finish()
    }
}

/// A session to store. Every field is caller-supplied: the storage layer has
/// no clock and does not mint ids.
#[derive(Clone, PartialEq, Eq)]
pub struct NewSession {
    /// Opaque session id (caller-minted).
    pub id: String,
    /// Owning user id.
    pub user_id: i64,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last activity time, Unix seconds.
    pub last_seen_at: i64,
    /// Absolute expiry, Unix seconds.
    pub expires_at: i64,
    /// CSRF token bound to this session.
    pub csrf_token: String,
    /// Originating user agent, if captured.
    pub user_agent: Option<String>,
    /// Originating IP, if captured.
    pub ip: Option<String>,
}

/// Persistence for the `sessions` table.
#[derive(Debug)]
pub struct SessionRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SessionRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a session and return the stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on an FK or other constraint
    /// violation, or any query failure.
    pub async fn create(&self, session: &NewSession) -> Result<SessionRecord, StorageError> {
        let record = sqlx::query_as!(
            SessionRecord,
            r#"INSERT INTO sessions
                   (id, user_id, created_at, last_seen_at, expires_at, csrf_token, user_agent, ip)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
               RETURNING
                   id,
                   user_id AS "user_id!: i64",
                   created_at AS "created_at!: i64",
                   last_seen_at AS "last_seen_at!: i64",
                   expires_at AS "expires_at!: i64",
                   csrf_token,
                   user_agent AS "user_agent?: String",
                   ip AS "ip?: String""#,
            session.id,
            session.user_id,
            session.created_at,
            session.last_seen_at,
            session.expires_at,
            session.csrf_token,
            session.user_agent,
            session.ip,
        )
        .fetch_one(self.pool.write())
        .await?;
        Ok(record)
    }

    /// Fetch a session by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: &str) -> Result<Option<SessionRecord>, StorageError> {
        let record = sqlx::query_as!(
            SessionRecord,
            r#"SELECT
                   id,
                   user_id AS "user_id!: i64",
                   created_at AS "created_at!: i64",
                   last_seen_at AS "last_seen_at!: i64",
                   expires_at AS "expires_at!: i64",
                   csrf_token,
                   user_agent AS "user_agent?: String",
                   ip AS "ip?: String"
               FROM sessions WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        Ok(record)
    }

    /// The sessions of `user_id` still live at `now` (Unix seconds), most
    /// recently seen first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn live_of_user(
        &self,
        user_id: i64,
        now: i64,
    ) -> Result<Vec<SessionRecord>, StorageError> {
        sqlx::query_as!(
            SessionRecord,
            r#"SELECT
                   id,
                   user_id AS "user_id!: i64",
                   created_at AS "created_at!: i64",
                   last_seen_at AS "last_seen_at!: i64",
                   expires_at AS "expires_at!: i64",
                   csrf_token,
                   user_agent AS "user_agent?: String",
                   ip AS "ip?: String"
               FROM sessions
               WHERE user_id = ?1 AND expires_at > ?2
               ORDER BY last_seen_at DESC, created_at DESC, id"#,
            user_id,
            now,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(Into::into)
    }

    /// Delete a single session by id; whether it existed.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: &str) -> Result<bool, StorageError> {
        sqlx::query!("DELETE FROM sessions WHERE id = ?1", id)
            .execute(self.pool.write())
            .await
            .map(|done| 0 < done.rows_affected())
            .map_err(Into::into)
    }

    /// Delete every session of `user_id` but `keep_id`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_others_of_user(
        &self,
        user_id: i64,
        keep_id: &str,
    ) -> Result<(), StorageError> {
        sqlx::query!(
            "DELETE FROM sessions WHERE user_id = ?1 AND id <> ?2",
            user_id,
            keep_id
        )
        .execute(self.pool.write())
        .await
        .map(|_| ())
        .map_err(Into::into)
    }

    /// Delete every session belonging to `user_id` (e.g. force logout).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_all_for_user(&self, user_id: i64) -> Result<(), StorageError> {
        delete_sessions_of(self.pool.write(), user_id).await
    }

    /// GC sweep — delete sessions whose `expires_at` is strictly before
    /// `now` (Unix seconds). Returns the number of rows removed.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_expired(&self, now: i64) -> Result<u64, StorageError> {
        let result = sqlx::query!("DELETE FROM sessions WHERE expires_at < ?1", now)
            .execute(self.pool.write())
            .await?;
        Ok(result.rows_affected())
    }
}

#[cfg(feature = "auth")]
impl SessionRepo<'_> {
    /// Record activity at `at` (Unix seconds), unless the stored activity is
    /// less than a minute older. Returns whether it was recorded.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn touch_last_seen(&self, id: &str, at: i64) -> Result<bool, StorageError> {
        let result = sqlx::query!(
            "UPDATE sessions SET last_seen_at = ?2 WHERE id = ?1 AND last_seen_at <= ?2 - ?3",
            id,
            at,
            LAST_USE_RESOLUTION_SECS,
        )
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() != 0)
    }
}

// Takes an executor so a caller's write transaction can revoke sessions too.
pub(crate) async fn delete_sessions_of<'e>(
    executor: impl SqliteExecutor<'e>,
    user_id: i64,
) -> Result<(), StorageError> {
    sqlx::query!("DELETE FROM sessions WHERE user_id = ?1", user_id)
        .execute(executor)
        .await?;
    Ok(())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::NewSession;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, storage};
    use cider_core::Role;
    use tempfile::TempDir;

    async fn storage_with_user() -> (Storage, TempDir, i64) {
        let TestStorage { storage, dir } = storage().await;
        let user = storage
            .users()
            .create("owner", "h", Role::User, 1)
            .await
            .expect("create user");
        (storage, dir, user.id)
    }

    fn sample(id: &str, user_id: i64, expires_at: i64) -> NewSession {
        NewSession {
            id: id.to_owned(),
            user_id,
            created_at: 100,
            last_seen_at: 100,
            expires_at,
            csrf_token: "csrf".to_owned(),
            user_agent: Some("agent".to_owned()),
            ip: Some("127.0.0.1".to_owned()),
        }
    }

    #[tokio::test]
    async fn create_then_round_trips_by_id() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let sessions = storage.sessions();
        let created = sessions
            .create(&sample("sess-1", user_id, 9_999))
            .await
            .expect("create");
        let loaded = sessions
            .by_id("sess-1")
            .await
            .expect("by_id")
            .expect("some");
        assert_eq!(created, loaded);
        assert_eq!(Some("agent".to_owned()), created.user_agent);
        assert_eq!(Some("127.0.0.1".to_owned()), created.ip);
    }

    #[cfg(feature = "auth")]
    #[tokio::test]
    async fn touch_last_seen_rewrites_activity_at_most_once_a_minute() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let sessions = storage.sessions();
        sessions
            .create(&sample("sess-2", user_id, 9_999))
            .await
            .expect("create");
        // Only `last_seen_at` is compared: the touch writes no other column.
        let mut seen = Vec::new();
        for at in [159, 160, 219, 555] {
            let recorded = sessions.touch_last_seen("sess-2", at).await.expect("touch");
            let loaded = sessions
                .by_id("sess-2")
                .await
                .expect("by_id")
                .expect("some");
            seen.push((recorded, loaded.last_seen_at));
        }
        assert_eq!(
            vec![(false, 100), (true, 160), (false, 160), (true, 555)],
            seen,
            "activity under a minute after the stored one leaves it",
        );
    }

    #[tokio::test]
    async fn delete_expired_removes_only_expired_rows() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let sessions = storage.sessions();
        sessions
            .create(&sample("expired", user_id, 50))
            .await
            .expect("create expired");
        sessions
            .create(&sample("active", user_id, 200))
            .await
            .expect("create active");
        // now = 100: expires_at 50 < 100 (gone), 200 >= 100 (kept).
        let removed = sessions.delete_expired(100).await.expect("gc");
        assert_eq!(1, removed);
        assert_eq!(None, sessions.by_id("expired").await.expect("expired gone"));
        assert!(
            sessions.by_id("active").await.expect("active").is_some(),
            "active session must survive the sweep",
        );
    }

    #[tokio::test]
    async fn delete_all_for_user_clears_every_session() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let sessions = storage.sessions();
        sessions
            .create(&sample("a", user_id, 9_999))
            .await
            .expect("a");
        sessions
            .create(&sample("b", user_id, 9_999))
            .await
            .expect("b");
        sessions
            .delete_all_for_user(user_id)
            .await
            .expect("delete all");
        assert_eq!(None, sessions.by_id("a").await.expect("a gone"));
        assert_eq!(None, sessions.by_id("b").await.expect("b gone"));
    }

    #[tokio::test]
    async fn live_of_user_lists_only_its_unexpired_sessions_most_recent_first() {
        let (storage, _dir, owner) = storage_with_user().await;
        let other = storage
            .users()
            .create("other", "h", Role::User, 1)
            .await
            .expect("create other")
            .id;
        let sessions = storage.sessions();
        for (id, user_id, last_seen_at, expires_at) in [
            ("older", owner, 200, 9_999),
            ("newer", owner, 300, 9_999),
            ("expired", owner, 400, 500),
            ("theirs", other, 500, 9_999),
        ] {
            let mut session = sample(id, user_id, expires_at);
            session.last_seen_at = last_seen_at;
            sessions.create(&session).await.expect("create");
        }

        let live: Vec<String> = sessions
            .live_of_user(owner, 500)
            .await
            .expect("live")
            .into_iter()
            .map(|record| record.id)
            .collect();

        assert_eq!(vec!["newer".to_owned(), "older".to_owned()], live);
    }

    #[tokio::test]
    async fn delete_others_of_user_keeps_the_named_session_and_other_users() {
        let (storage, _dir, owner) = storage_with_user().await;
        let other = storage
            .users()
            .create("other", "h", Role::User, 1)
            .await
            .expect("create other")
            .id;
        let sessions = storage.sessions();
        for (id, user_id) in [
            ("this", owner),
            ("phone", owner),
            ("laptop", owner),
            ("theirs", other),
        ] {
            sessions
                .create(&sample(id, user_id, 9_999))
                .await
                .expect("create");
        }

        sessions
            .delete_others_of_user(owner, "this")
            .await
            .expect("delete others");

        let mut left = Vec::new();
        for id in ["this", "phone", "laptop", "theirs"] {
            left.push(sessions.by_id(id).await.expect("by_id").is_some());
        }
        assert_eq!(vec![true, false, false, true], left);
    }

    #[tokio::test]
    async fn delete_removes_single_session() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let sessions = storage.sessions();
        sessions
            .create(&sample("one", user_id, 9_999))
            .await
            .expect("create");
        let first = sessions.delete("one").await.expect("delete");
        let again = sessions.delete("one").await.expect("delete again");
        assert_eq!(
            (true, false),
            (first, again),
            "a delete says whether it ended a session"
        );
        assert_eq!(None, sessions.by_id("one").await.expect("gone"));
    }

    #[tokio::test]
    async fn debug_redacts_the_id_and_the_csrf_token() {
        let (storage, _dir, user_id) = storage_with_user().await;
        let record = storage
            .sessions()
            .create(&sample("the-cookie-value", user_id, 9_999))
            .await
            .expect("create");
        assert_eq!(
            format!(
                "SessionRecord {{ id: \"<redacted>\", user_id: {user_id}, created_at: 100, \
                 last_seen_at: 100, expires_at: 9999, csrf_token: \"<redacted>\", \
                 user_agent: Some(\"agent\"), ip: Some(\"127.0.0.1\") }}"
            ),
            format!("{record:?}"),
        );
    }
}
