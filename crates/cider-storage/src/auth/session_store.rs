//! SQLite-backed [`SessionStore`] implementation.

use async_trait::async_trait;
use cider_common::auth::session::{Session, SessionStore};
use cider_common::error::CiderError;

use crate::pool::Pool;
use crate::repo::credential;
use crate::repo::session::{NewSession, SessionRecord, SessionRepo};

/// SQLite implementation of [`SessionStore`].
///
/// Holds a [`Pool`] (Arc-backed, cheap to clone, `'static`) rather than a
/// borrowed `Storage`, so the store is `Send + Sync + 'static` and can later be
/// shared as `Arc<dyn SessionStore>` across handlers. Each call binds a
/// short-lived [`SessionRepo`] to the owned pool.
#[derive(Clone, Debug)]
pub struct SqliteSessionStore {
    pool: Pool,
}

impl SqliteSessionStore {
    #[must_use]
    pub const fn new(pool: Pool) -> Self {
        Self { pool }
    }

    fn sessions(&self) -> SessionRepo<'_> {
        SessionRepo::new(&self.pool)
    }
}

// The two types mirror each other field-for-field.
fn record_to_session(record: SessionRecord) -> Session {
    Session {
        id: record.id,
        user_id: record.user_id,
        created_at: record.created_at,
        last_seen_at: record.last_seen_at,
        expires_at: record.expires_at,
        csrf_token: record.csrf_token,
        user_agent: record.user_agent,
        ip: record.ip,
    }
}

fn session_to_new(session: &Session) -> NewSession {
    NewSession {
        id: session.id.clone(),
        user_id: session.user_id,
        created_at: session.created_at,
        last_seen_at: session.last_seen_at,
        expires_at: session.expires_at,
        csrf_token: session.csrf_token.clone(),
        user_agent: session.user_agent.clone(),
        ip: session.ip.clone(),
    }
}

#[async_trait]
impl SessionStore for SqliteSessionStore {
    async fn create_session(
        &self,
        user_id: i64,
        ttl_secs: i64,
        now: i64,
        user_agent: Option<String>,
        ip: Option<String>,
    ) -> Result<Session, CiderError> {
        let session = Session::new_random(user_id, ttl_secs, now, user_agent, ip);
        let repo = self.sessions();
        repo.create(&session_to_new(&session)).await?;
        // Sessions are only minted here, so pruning the dead ones at the same
        // point bounds the table without a background job. The prune is
        // best-effort: it must never fail the login it rides on.
        if let Err(err) = repo.delete_expired(now).await {
            tracing::warn!(error = %err, "pruning expired sessions failed");
        }
        Ok(session)
    }

    async fn lookup_session(&self, id: &str, now: i64) -> Result<Option<Session>, CiderError> {
        let repo = self.sessions();
        let Some(record) = repo.by_id(id).await? else {
            return Ok(None);
        };
        let mut session = record_to_session(record);
        // Expired sessions are dead: never touched (touching resurrects the
        // sliding window), reported absent.
        if session.expires_at <= now {
            return Ok(None);
        }
        if credential::last_use_due(Some(session.last_seen_at), now)
            && repo.touch_last_seen(id, now).await?
        {
            session.last_seen_at = now;
        }
        Ok(Some(session))
    }

    async fn revoke_session(&self, id: &str) -> Result<(), CiderError> {
        self.sessions().delete(id).await?;
        Ok(())
    }

    async fn revoke_all_sessions(&self, user_id: i64) -> Result<(), CiderError> {
        self.sessions().delete_all_for_user(user_id).await?;
        Ok(())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::SqliteSessionStore;
    use cider_common::auth::LAST_USE_RESOLUTION_SECS;
    use cider_common::auth::session::SessionStore;
    use cider_core::Role;
    use tempfile::TempDir;

    use crate::pool::contention::hold_write_lock;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, storage};

    async fn store_with_user() -> (SqliteSessionStore, Storage, TempDir, i64) {
        let TestStorage { storage, dir } = storage().await;
        let user = storage
            .users()
            .create("owner", "h", Role::User, 1)
            .await
            .expect("create user");
        let store = SqliteSessionStore::new(storage.pool().clone());
        (store, storage, dir, user.id)
    }

    #[tokio::test]
    async fn create_then_lookup_round_trips() {
        let (store, _storage, _dir, user_id) = store_with_user().await;
        let created = store
            .create_session(
                user_id,
                3_600,
                1_000,
                Some("agent/1.0".to_owned()),
                Some("203.0.113.7".to_owned()),
            )
            .await
            .expect("create");
        assert_eq!(user_id, created.user_id);
        assert_eq!(1_000, created.created_at);
        assert_eq!(4_600, created.expires_at);

        // Lookup within the throttle window: no touch, value unchanged.
        let looked = store
            .lookup_session(&created.id, 1_001)
            .await
            .expect("lookup")
            .expect("some");
        assert_eq!(created, looked);
    }

    #[tokio::test]
    async fn a_new_session_prunes_sessions_that_have_expired() {
        let (store, storage, _dir, user_id) = store_with_user().await;
        let expired = store
            .create_session(user_id, 100, 1_000, None, None)
            .await
            .expect("create expired");
        let live = store
            .create_session(user_id, 10_000, 1_000, None, None)
            .await
            .expect("create live");

        let fresh = store
            .create_session(user_id, 3_600, 2_000, None, None)
            .await
            .expect("create at a later instant");

        let mut kept = Vec::new();
        for id in [&expired.id, &live.id, &fresh.id] {
            if storage.sessions().by_id(id).await.expect("by_id").is_some() {
                kept.push(id.clone());
            }
        }
        assert_eq!(vec![live.id.clone(), fresh.id.clone()], kept);
    }

    #[tokio::test]
    async fn lookup_touches_last_seen_only_after_the_throttle_window() {
        let (store, storage, _dir, user_id) = store_with_user().await;
        let created = store
            .create_session(user_id, 10_000, 1_000, None, None)
            .await
            .expect("create");

        // Two quick lookups inside the window: both return the original
        // last_seen_at and write nothing.
        let a = store
            .lookup_session(&created.id, 1_010)
            .await
            .expect("lookup a")
            .expect("some a");
        assert_eq!(1_000, a.last_seen_at);
        let b = store
            .lookup_session(&created.id, 1_020)
            .await
            .expect("lookup b")
            .expect("some b");
        assert_eq!(1_000, b.last_seen_at);
        assert_eq!(
            1_000,
            storage
                .sessions()
                .by_id(&created.id)
                .await
                .expect("by_id")
                .expect("row")
                .last_seen_at,
            "no write inside the throttle window",
        );

        // A lookup at/after the window writes the new value and reflects it.
        let after_now = 1_000 + LAST_USE_RESOLUTION_SECS;
        let c = store
            .lookup_session(&created.id, after_now)
            .await
            .expect("lookup c")
            .expect("some c");
        assert_eq!(after_now, c.last_seen_at);
        assert_eq!(
            after_now,
            storage
                .sessions()
                .by_id(&created.id)
                .await
                .expect("by_id")
                .expect("row")
                .last_seen_at,
            "write lands once the window elapses",
        );
    }

    #[tokio::test]
    async fn a_lookup_inside_the_resolution_window_never_waits_for_the_writer() {
        let (store, storage, _dir, user_id) = store_with_user().await;
        let created = store
            .create_session(user_id, 3_600, 1_000, None, None)
            .await
            .expect("create");

        // A long write unit (a scan batch, an import) holds the one writer.
        let looked = hold_write_lock(storage.pool())
            .await
            .answer_without_the_writer(store.lookup_session(&created.id, 1_001))
            .await
            .expect("lookup");
        assert_eq!(Some(created), looked);
    }

    #[tokio::test]
    async fn expired_session_yields_none_and_is_not_touched() {
        let (store, storage, _dir, user_id) = store_with_user().await;
        // ttl 0 → expires_at == created_at; any now > that is expired.
        let created = store
            .create_session(user_id, 0, 1_000, None, None)
            .await
            .expect("create");

        let looked = store
            .lookup_session(&created.id, 1_000 + LAST_USE_RESOLUTION_SECS + 5)
            .await
            .expect("lookup");
        assert_eq!(None, looked, "expired session reads as absent");

        // last_seen_at must not have moved despite a now far past the window.
        assert_eq!(
            1_000,
            storage
                .sessions()
                .by_id(&created.id)
                .await
                .expect("by_id")
                .expect("row still present")
                .last_seen_at,
            "expired session must not be touched",
        );
    }

    #[tokio::test]
    async fn expiry_boundary_is_inclusive() {
        let (store, _storage, _dir, user_id) = store_with_user().await;
        let created = store
            .create_session(user_id, 100, 1_000, None, None)
            .await
            .expect("create");
        // expires_at == 1_100; now == expires_at is expired (<= now).
        assert_eq!(
            None,
            store
                .lookup_session(&created.id, 1_100)
                .await
                .expect("lookup at boundary"),
            "expires_at <= now is expired",
        );
        // One second before expiry is live.
        assert!(
            store
                .lookup_session(&created.id, 1_099)
                .await
                .expect("lookup before boundary")
                .is_some(),
            "still live one second before expiry",
        );
    }

    #[tokio::test]
    async fn revoke_then_lookup_yields_none_and_is_idempotent() {
        let (store, _storage, _dir, user_id) = store_with_user().await;
        let created = store
            .create_session(user_id, 9_999, 1_000, None, None)
            .await
            .expect("create");
        store.revoke_session(&created.id).await.expect("revoke");
        assert_eq!(
            None,
            store
                .lookup_session(&created.id, 1_001)
                .await
                .expect("lookup after revoke"),
        );
        // Revoking an absent id is Ok (idempotent).
        store
            .revoke_session(&created.id)
            .await
            .expect("second revoke idempotent");
        store
            .revoke_session("never-existed")
            .await
            .expect("revoking absent id is Ok");
    }

    #[tokio::test]
    async fn revoke_all_clears_every_session_for_the_user() {
        let (store, _storage, _dir, user_id) = store_with_user().await;
        let a = store
            .create_session(user_id, 9_999, 1_000, None, None)
            .await
            .expect("a");
        let b = store
            .create_session(user_id, 9_999, 1_000, None, None)
            .await
            .expect("b");
        store
            .revoke_all_sessions(user_id)
            .await
            .expect("revoke all");
        assert_eq!(
            None,
            store.lookup_session(&a.id, 1_001).await.expect("lookup a"),
        );
        assert_eq!(
            None,
            store.lookup_session(&b.id, 1_001).await.expect("lookup b"),
        );
        // Idempotent on an already-clear user.
        store
            .revoke_all_sessions(user_id)
            .await
            .expect("revoke all idempotent");
    }
}
