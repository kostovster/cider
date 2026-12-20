//! Calendar-feed token persistence.
//!
//! Backs the public `GET /api/calendar.ics` feed's token authentication. A
//! token is an operator-level credential (no owning user — deliberately not the
//! user-scoped `api_keys` table): only its HMAC fingerprint + non-secret lookup
//! prefix are stored, never the plaintext.

use cider_common::auth::LAST_USE_RESOLUTION_SECS;
use cider_common::auth::calendar_token::{lookup_prefix, verify_calendar_token};
use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::credential;

/// A row of the `calendar_tokens` table. Pure DTO — public fields per the DTO
/// exception to *Encapsulate struct data*. Carries `token_hash`; the redacted
/// listing type is [`CalendarTokenView`].
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CalendarToken {
    /// Surrogate primary key.
    pub id: i64,
    /// Non-secret leading fragment, indexed for the verification candidate set.
    pub prefix: String,
    /// Opaque HMAC fingerprint of the full token (the storage layer never sees
    /// the plaintext).
    pub token_hash: String,
    /// Operator-chosen label, when given.
    pub name: Option<String>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last use time, Unix seconds, or `None` if never used.
    pub last_used_at: Option<i64>,
    /// Expiry time, Unix seconds, or `None` for a token that never expires.
    pub expires_at: Option<i64>,
    /// Whether the token has been revoked (soft delete).
    pub revoked: bool,
}

/// A redacted view of a calendar token for listing — carries no `token_hash`
/// and no plaintext, so it is structurally incapable of leaking the secret.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CalendarTokenView {
    /// Surrogate primary key (the revoke target).
    pub id: i64,
    /// Non-secret lookup prefix, shown so the operator can identify a token.
    pub prefix: String,
    /// Operator-chosen label, when given.
    pub name: Option<String>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last use time, Unix seconds, or `None` if never used.
    pub last_used_at: Option<i64>,
    /// Expiry time, Unix seconds, or `None` for a token that never expires.
    pub expires_at: Option<i64>,
    /// Whether the token has been revoked.
    pub revoked: bool,
}

/// Persistence for the `calendar_tokens` table.
#[derive(Debug)]
pub struct CalendarTokenRepo<'a> {
    pool: &'a Pool,
}

impl<'a> CalendarTokenRepo<'a> {
    const KIND: &'static str = "calendar token";

    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a calendar token (storing only its hash + prefix) and return the
    /// stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn create(
        &self,
        prefix: &str,
        token_hash: &str,
        name: Option<&str>,
        created_at: i64,
        expires_at: Option<i64>,
    ) -> Result<CalendarToken, StorageError> {
        let record = sqlx::query_as!(
            CalendarToken,
            r#"INSERT INTO calendar_tokens (prefix, token_hash, name, created_at, expires_at)
               VALUES (?1, ?2, ?3, ?4, ?5)
               RETURNING
                   id AS "id!: i64",
                   prefix,
                   token_hash,
                   name AS "name?: String",
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64",
                   expires_at AS "expires_at?: i64",
                   revoked AS "revoked!: bool""#,
            prefix,
            token_hash,
            name,
            created_at,
            expires_at,
        )
        .fetch_one(self.pool.write())
        .await?;
        Ok(record)
    }

    /// Fetch every token whose stored `prefix` equals `prefix`, oldest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn by_prefix(&self, prefix: &str) -> Result<Vec<CalendarToken>, StorageError> {
        let records = sqlx::query_as!(
            CalendarToken,
            r#"SELECT
                   id AS "id!: i64",
                   prefix,
                   token_hash,
                   name AS "name?: String",
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64",
                   expires_at AS "expires_at?: i64",
                   revoked AS "revoked!: bool"
               FROM calendar_tokens WHERE prefix = ?1 ORDER BY id"#,
            prefix,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(records)
    }

    /// Verify a presented plaintext token under `hmac_key` at wall-clock `now`
    /// (Unix seconds), returning the matched token or `None`.
    ///
    /// Only a token that is neither revoked nor expired matches. A match
    /// records its use at most once a minute; a failed record is logged and
    /// never fails the verify. A malformed token is rejected without a DB
    /// round-trip.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the candidate tokens cannot be read.
    pub async fn verify(
        &self,
        token: &str,
        hmac_key: &[u8],
        now: i64,
    ) -> Result<Option<CalendarToken>, StorageError> {
        let Some(prefix) = lookup_prefix(token) else {
            return Ok(None);
        };
        let candidates = self.by_prefix(&prefix).await?;
        let matched = credential::verified(
            candidates,
            |candidate| verify_calendar_token(token, &candidate.token_hash, hmac_key),
            |candidate| {
                !candidate.revoked && candidate.expires_at.is_none_or(|expiry| now < expiry)
            },
        );
        match matched {
            Some(token) if credential::last_use_due(token.last_used_at, now) => {
                let recorded = self.touch_last_used(token.id, now).await;
                Ok(Some(CalendarToken {
                    last_used_at: credential::last_used_at(
                        recorded,
                        now,
                        token.last_used_at,
                        credential::Identity {
                            kind: Self::KIND,
                            id: token.id,
                        },
                    ),
                    ..token
                }))
            }
            Some(token) => Ok(Some(token)),
            None => Ok(None),
        }
    }

    /// List every calendar token, redacted (no hash), oldest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<CalendarTokenView>, StorageError> {
        let records = sqlx::query_as!(
            CalendarTokenView,
            r#"SELECT
                   id AS "id!: i64",
                   prefix,
                   name AS "name?: String",
                   created_at AS "created_at!: i64",
                   last_used_at AS "last_used_at?: i64",
                   expires_at AS "expires_at?: i64",
                   revoked AS "revoked!: bool"
               FROM calendar_tokens ORDER BY id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(records)
    }

    /// Revoke a calendar token by id (soft delete). Idempotent: revoking an
    /// already-revoked or absent id is a no-op success.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn revoke(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("UPDATE calendar_tokens SET revoked = 1 WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    async fn touch_last_used(&self, id: i64, at: i64) -> Result<bool, StorageError> {
        let result = sqlx::query!(
            "UPDATE calendar_tokens SET last_used_at = ?2
              WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - ?3)",
            id,
            at,
            LAST_USE_RESOLUTION_SECS,
        )
        .execute(self.pool.write())
        .await?;
        Ok(result.rows_affected() != 0)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::auth::calendar_token::GeneratedCalendarToken;

    use crate::pool::contention::hold_write_lock;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, storage};

    const HMAC_KEY: &[u8] = b"calendar-token-test-hmac-key";

    async fn mint(
        storage: &Storage,
        name: Option<&str>,
        created_at: i64,
        expires_at: Option<i64>,
    ) -> (super::CalendarToken, String) {
        let generated = GeneratedCalendarToken::mint(HMAC_KEY);
        let record = storage
            .calendar_tokens()
            .create(
                &generated.prefix,
                &generated.token_hash,
                name,
                created_at,
                expires_at,
            )
            .await
            .expect("create");
        (record, generated.plaintext.to_string())
    }

    #[tokio::test]
    async fn create_stores_only_the_hash_and_prefix_never_the_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (record, plaintext) = mint(&storage, Some("phone"), 100, None).await;
        assert_ne!(
            plaintext, record.token_hash,
            "hash must not equal plaintext"
        );
        assert!(
            !record.token_hash.contains(&plaintext),
            "hash must not contain the plaintext",
        );
        assert_eq!(Some("phone".to_owned()), record.name);
        assert!(!record.revoked);
        assert_eq!(None, record.expires_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_accepts_a_valid_token_and_touches_last_used() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_record, plaintext) = mint(&storage, None, 100, None).await;
        let verified = storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 500)
            .await
            .expect("verify")
            .expect("token accepted");
        assert_eq!(Some(500), verified.last_used_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_rejects_a_wrong_token() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _ = mint(&storage, None, 100, None).await;
        let result = storage
            .calendar_tokens()
            .verify("cal_definitely-not-a-real-token-000000", HMAC_KEY, 500)
            .await
            .expect("verify");
        assert!(result.is_none(), "a wrong token must be rejected");
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_rejects_under_a_different_hmac_key() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_record, plaintext) = mint(&storage, None, 100, None).await;
        let result = storage
            .calendar_tokens()
            .verify(&plaintext, b"a-completely-different-key", 500)
            .await
            .expect("verify");
        assert!(
            result.is_none(),
            "a token minted under one key must fail another"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_rewrites_last_used_at_at_most_once_a_minute() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (record, plaintext) = mint(&storage, None, 100, None).await;
        let mut seen = Vec::new();
        for now in [1_000, 1_059, 1_060] {
            let matched = storage
                .calendar_tokens()
                .verify(&plaintext, HMAC_KEY, now)
                .await
                .expect("verify")
                .expect("a live token matches");
            let stored = storage
                .calendar_tokens()
                .by_prefix(&record.prefix)
                .await
                .expect("by_prefix")
                .into_iter()
                .find(|token| token.id == record.id)
                .expect("the token row");
            seen.push((matched.last_used_at, stored.last_used_at));
        }
        assert_eq!(
            vec![
                (Some(1_000), Some(1_000)),
                (Some(1_000), Some(1_000)),
                (Some(1_060), Some(1_060)),
            ],
            seen,
            "a feed poll under a minute after the stored use leaves it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_inside_the_resolution_window_never_waits_for_the_writer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (record, plaintext) = mint(&storage, None, 100, None).await;
        let tokens = storage.calendar_tokens();
        tokens
            .verify(&plaintext, HMAC_KEY, 1_000)
            .await
            .expect("the first use verifies")
            .expect("a live token matches");

        // A long write unit (a scan batch, an import) holds the one writer.
        let verified = hold_write_lock(storage.pool())
            .await
            .answer_without_the_writer(tokens.verify(&plaintext, HMAC_KEY, 1_030))
            .await
            .expect("verify");
        assert_eq!(
            Some(super::CalendarToken {
                last_used_at: Some(1_000),
                ..record
            }),
            verified,
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_answers_a_token_whose_use_cannot_be_recorded() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (record, plaintext) = mint(&storage, None, 100, None).await;
        storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 500)
            .await
            .expect("the first use verifies")
            .expect("a live token matches");
        sqlx::query(
            "CREATE TRIGGER refuse_last_use BEFORE UPDATE OF last_used_at ON calendar_tokens
             BEGIN SELECT RAISE(ABORT, 'last use refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("fail every later last-use write");

        let verified = storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 1_000)
            .await
            .expect("a failed last-use write never fails the verify");

        assert_eq!(
            Some(super::CalendarToken {
                last_used_at: Some(500),
                ..record
            }),
            verified,
            "the token still matches and keeps its stored last use",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_rejects_an_expired_token() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // expires at 400; verifying at 500 is past expiry.
        let (_record, plaintext) = mint(&storage, None, 100, Some(400)).await;
        let result = storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 500)
            .await
            .expect("verify");
        assert!(result.is_none(), "an expired token must be rejected");
        // Just-before expiry is still valid (`now < expiry`).
        let valid = storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 399)
            .await
            .expect("verify");
        assert!(valid.is_some(), "a not-yet-expired token is accepted");
        storage.close().await;
    }

    #[tokio::test]
    async fn verify_rejects_a_revoked_token() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (record, plaintext) = mint(&storage, None, 100, None).await;
        storage
            .calendar_tokens()
            .revoke(record.id)
            .await
            .expect("revoke");
        let result = storage
            .calendar_tokens()
            .verify(&plaintext, HMAC_KEY, 500)
            .await
            .expect("verify");
        assert!(result.is_none(), "a revoked token must be rejected");
        storage.close().await;
    }

    #[tokio::test]
    async fn list_is_redacted_and_ordered() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (first, _p1) = mint(&storage, Some("a"), 100, None).await;
        let (second, _p2) = mint(&storage, Some("b"), 200, Some(9_999)).await;
        let rows = storage.calendar_tokens().list().await.expect("list");
        assert_eq!(2, rows.len());
        assert_eq!(first.id, rows[0].id);
        assert_eq!(second.id, rows[1].id);
        assert_eq!(Some("a".to_owned()), rows[0].name);
        assert_eq!(Some(9_999), rows[1].expires_at);
        // The view type structurally cannot carry the hash — assert no stored
        // hash appears in any rendered row as a belt-and-braces check.
        for row in &rows {
            let rendered = format!("{row:?}");
            assert!(
                !rendered.contains(&first.token_hash),
                "redacted view must not contain a hash",
            );
            assert!(
                !rendered.contains(&second.token_hash),
                "redacted view must not contain a hash",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn revoke_is_idempotent_on_absent_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .calendar_tokens()
            .revoke(9_999)
            .await
            .expect("revoke absent id is a no-op");
        storage.close().await;
    }
}
