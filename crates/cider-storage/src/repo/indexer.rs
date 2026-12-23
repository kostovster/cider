//! Indexer configuration persistence.
//!
//! The auth credential is encrypted at rest:
//! [`IndexerRepo`] holds an [`Encryptor`], stores the auth method as a
//! plaintext `auth_kind` discriminator and the secret as a single encrypted
//! serde_json blob in `auth_secret_enc`. Callers pass and receive an
//! in-memory [`IndexerAuth`] whose secrets are plaintext; the ciphertext
//! lives in the DB and never escapes the repo.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use cider_core::{
    AuthKind, FormLoginCredential, IndexerAuth, IndexerCategory, IndexerTimeout, TrackerKind,
};

use sqlx::{Executor, Sqlite, SqliteConnection};

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::SitOut;
use crate::repo::sit_out::{self, DialEdit};
use crate::repo::slskd::{self, SharedEdit, SlskdHalf};

/// A configured indexer with its auth in plaintext.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct
/// data* — but `auth` only ever holds decrypted plaintext; the ciphertext
/// lives in the DB and never escapes the repo. [`IndexerAuth`]'s own `Debug`
/// redacts every secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Which adapter serves it.
    pub kind: TrackerKind,
    /// Base URL of the indexer.
    pub url: String,
    /// Decrypted authentication credential.
    pub auth: IndexerAuth,
    /// Categories this indexer is queried for, in stored order.
    pub categories: Vec<IndexerCategory>,
    /// Whether the search loop includes this indexer.
    pub enabled: bool,
    /// Fan-out ordering weight; lower runs first.
    pub priority: i64,
    /// Per-request HTTP timeout override, or `None` to use the shared client
    /// default. Raised for slow-but-alive upstreams.
    pub timeout_secs: Option<IndexerTimeout>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// Last probe time, Unix seconds, or `None` if never probed.
    pub last_health_check_at: Option<i64>,
    /// Its open run of failures, or `None`.
    pub sit_out: Option<SitOut>,
}

impl IndexerRecord {
    /// Whether the default searches leave it out at `now` (Unix seconds):
    /// its run holds.
    #[must_use]
    pub fn sits_out_default_search(&self, now: i64) -> bool {
        self.sit_out.as_ref().is_some_and(|run| run.holds(now))
    }

    /// This record as [`IndexerRepo::update`] would store it after `update`,
    /// computed without touching the database, so a caller can probe edited
    /// settings before they are saved. Its run is left as it is.
    ///
    /// Like `update`, an omitted credential keeps the stored one even when
    /// `update` changes the URL. A caller that dials the result must first
    /// refuse sending a stored secret to a changed host.
    ///
    /// # Errors
    /// Returns [`StorageError::MalformedData`] when `update` changes the auth
    /// to `form_login` from another kind without both username and password,
    /// the same refusal [`IndexerRepo::update`] gives.
    pub fn with_update(self, update: &IndexerUpdate) -> Result<Self, StorageError> {
        let IndexerUpdate {
            name,
            url,
            auth,
            form_login_merge,
            categories,
            enabled,
            priority,
            timeout_secs,
        } = update;
        let auth = match (auth, form_login_merge) {
            (Some(auth), _) => auth.clone(),
            (None, Some(merge)) => merge_form_login(&self.auth, merge)?,
            (None, None) => self.auth,
        };
        Ok(Self {
            name: name.clone().unwrap_or(self.name),
            url: url.clone().unwrap_or(self.url),
            auth,
            categories: categories.clone().unwrap_or(self.categories),
            enabled: enabled.unwrap_or(self.enabled),
            priority: priority.unwrap_or(self.priority),
            timeout_secs: timeout_secs.or(self.timeout_secs),
            ..self
        })
    }
}

/// Input to [`IndexerRepo::create`]. Carries the plaintext credential; the
/// repo encrypts the secret before it reaches the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIndexer {
    /// Operator-chosen label.
    pub name: String,
    /// Which adapter serves it.
    pub kind: TrackerKind,
    /// Base URL of the indexer.
    pub url: String,
    /// Plaintext authentication credential.
    pub auth: IndexerAuth,
    /// Categories this indexer is queried for, in order.
    pub categories: Vec<IndexerCategory>,
    /// Whether the search loop includes this indexer.
    pub enabled: bool,
    /// Fan-out ordering weight; lower runs first.
    pub priority: i64,
    /// Per-request HTTP timeout override, or `None` for the shared client
    /// default.
    pub timeout_secs: Option<IndexerTimeout>,
    /// Creation time, Unix seconds.
    pub created_at: i64,
}

/// Partial update for [`IndexerRepo::update`] (PATCH semantics).
///
/// Per-field merge for a `form_login` credential update. Unlike the whole-auth
/// replace path (`IndexerUpdate::auth`), a `None` field here keeps the stored
/// value, so the caller can rotate the password without resending — or wiping —
/// the username, and vice versa. The username is never returned to the client,
/// so it cannot round-trip; this is the only way to change one field without
/// destroying the other. `Debug` redacts the password.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct FormLoginUpdate {
    /// New username, or `None` to keep the stored one.
    pub username: Option<String>,
    /// New password, or `None` to keep the stored one.
    pub password: Option<String>,
}

impl fmt::Debug for FormLoginUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormLoginUpdate")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .finish()
    }
}

/// A partial update for an indexer row.
///
/// Every field is optional: a `None` field leaves the stored column
/// unchanged; a `Some` replaces it. For `auth`, a `None` leaves the stored
/// `auth_kind` + `auth_secret_enc` as-is, while a `Some` replaces both. This
/// preserves the rotate-or-keep invariant — there is no "clear the auth"
/// operation short of `Some(IndexerAuth::None)`.
///
/// `form_login_merge` is the per-field path for an existing `form_login`
/// credential (see [`FormLoginUpdate`]); it is mutually exclusive with `auth`
/// and only applies when the stored credential is already `form_login`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexerUpdate {
    /// New display name, or `None` to leave unchanged.
    pub name: Option<String>,
    /// New base URL, or `None` to leave unchanged.
    pub url: Option<String>,
    /// New auth to replace the stored one, or `None` to keep it.
    pub auth: Option<IndexerAuth>,
    /// Per-field merge into the stored `form_login` credential. Mutually
    /// exclusive with `auth`.
    pub form_login_merge: Option<FormLoginUpdate>,
    /// New categories, or `None` to leave unchanged.
    pub categories: Option<Vec<IndexerCategory>>,
    /// New enabled flag, or `None` to leave unchanged.
    pub enabled: Option<bool>,
    /// New priority, or `None` to leave unchanged.
    pub priority: Option<i64>,
    /// New per-request timeout override, or `None` to leave the stored value
    /// unchanged. A `Some(v)` sets it (an explicit `10` reproduces the client
    /// default).
    pub timeout_secs: Option<IndexerTimeout>,
}

// The raw `indexers` row as it sits in SQLite — `auth_secret_enc` still encrypted, `categories` still a JSON string.
struct IndexerRow {
    id: i64,
    name: String,
    kind: String,
    url: String,
    auth_kind: String,
    auth_secret_enc: Option<Vec<u8>>,
    categories: String,
    enabled: bool,
    priority: i64,
    timeout_secs: Option<i64>,
    created_at: i64,
    last_health_check_at: Option<i64>,
    sit_out_cause: Option<String>,
    sit_out_since: Option<i64>,
    sit_out_until: Option<i64>,
    sit_out_strikes: Option<i64>,
    sit_out_detail: Option<String>,
    sit_out_judge: Option<String>,
}

// `IndexerRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! indexer_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   name,
                   kind,
                   url,
                   auth_kind,
                   auth_secret_enc AS "auth_secret_enc?: Vec<u8>",
                   categories,
                   enabled AS "enabled!: bool",
                   priority AS "priority!: i64",
                   timeout_secs AS "timeout_secs?: i64",
                   created_at AS "created_at!: i64",
                   last_health_check_at AS "last_health_check_at?: i64",
                   sit_out_cause AS "sit_out_cause?: String",
                   sit_out_since AS "sit_out_since?: i64",
                   sit_out_until AS "sit_out_until?: i64",
                   sit_out_strikes AS "sit_out_strikes?: i64",
                   sit_out_detail AS "sit_out_detail?: String",
                   sit_out_judge AS "sit_out_judge?: String""#
        ] $($rest)*)
    };
}

// Encoded auth ready for a row write: the plaintext discriminator and the encrypted secret blob (`None` for [`AuthKind::None`]).
struct EncodedAuth {
    kind: String,
    secret_enc: Option<Vec<u8>>,
}

/// Persistence for the `indexers` table. Holds the [`Encryptor`] so the
/// `auth_secret_enc` column is transparently encrypted on write and decrypted
/// on read.
pub struct IndexerRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> IndexerRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Insert an indexer and return the stored row with its secret decrypted.
    /// Of an slskd that is its source alone, without its download client.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if encryption fails,
    /// [`StorageError::Json`] if the auth or `categories` cannot be
    /// serialised, [`StorageError::MalformedData`] if a read-back row is
    /// inconsistent, or [`StorageError::Query`] on any query failure.
    pub async fn create(&self, indexer: &NewIndexer) -> Result<IndexerRecord, StorageError> {
        insert(self.pool.write(), self.encryptor, indexer).await
    }

    /// Fetch an indexer by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] / [`StorageError::Json`] /
    /// [`StorageError::MalformedData`] if a stored value cannot be decoded,
    /// or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<IndexerRecord>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            IndexerRow,
            r#"SELECT
                   "# + indexer_row!() + r#"
               FROM indexers WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(|row| decrypt_row(self.encryptor, row)).transpose()
    }

    /// List every indexer, lowest `priority` first then by id.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] / [`StorageError::Json`] /
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<IndexerRecord>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            IndexerRow,
            r#"SELECT
                   "# + indexer_row!() + r#"
               FROM indexers ORDER BY priority, id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| decrypt_row(self.encryptor, row))
            .collect()
    }

    /// Whether any indexer is enabled, one whose stored values do not decode
    /// included.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn any_enabled(&self) -> Result<bool, StorageError> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM indexers WHERE enabled = 1)")
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// Apply a partial update made at `at` (Unix seconds) and return the stored
    /// row with its secret decrypted, or `None` if no row has `id`.
    ///
    /// A new address, credential or timeout may make its run of failures due at
    /// once. An slskd's new address and key reach its download client too.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] if the new address is another slskd's, or a
    /// crypto, decode, serialisation or query failure; nothing is written then.
    pub async fn update(
        &self,
        id: i64,
        update: &IndexerUpdate,
        at: i64,
    ) -> Result<Option<IndexerRecord>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let Some(current) = row(&mut tx, id).await? else {
            return Ok(None);
        };
        if decode_kind(id, &current.kind)? == TrackerKind::Soulseek {
            let edit = SharedEdit {
                from: &current.url,
                to: update.url.as_deref(),
                key: match &update.auth {
                    Some(IndexerAuth::ApiKey(credential)) => Some(credential.key()),
                    _ => None,
                },
            };
            slskd::carry(&mut tx, self.encryptor, SlskdHalf::Source, edit, at).await?;
        }
        let written = write(&mut tx, self.encryptor, id, update, at).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// Delete an indexer by id.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM indexers WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }
}

/// Insert `indexer` on the caller's executor, its secret encrypted.
///
/// # Errors
/// A crypto, serialisation, decode or query failure.
pub async fn insert<'executor, E>(
    executor: E,
    encryptor: &Encryptor,
    indexer: &NewIndexer,
) -> Result<IndexerRecord, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let encoded = encode_auth(encryptor, &indexer.auth)?;
    let categories = encode_categories(&indexer.categories)?;
    let timeout_secs = indexer.timeout_secs.map(encode_timeout);
    let row = super::with_sql!(sqlx::query_as {
        IndexerRow,
        r#"INSERT INTO indexers
                   (name, kind, url, auth_kind, auth_secret_enc, categories,
                    enabled, priority, timeout_secs, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
               RETURNING
                   "# + indexer_row!(),
        indexer.name,
        indexer.kind.as_str(),
        indexer.url,
        encoded.kind,
        encoded.secret_enc,
        categories,
        indexer.enabled,
        indexer.priority,
        timeout_secs,
        indexer.created_at,
    })
    .fetch_one(executor)
    .await?;
    decrypt_row(encryptor, row)
}

/// Write `update` to indexer `id` alone, on the caller's transaction, with
/// what its run of failures owes a new address, credential or timeout; `None`
/// when no row has `id`.
///
/// # Errors
/// A crypto, serialisation, decode or query failure.
pub async fn write(
    conn: &mut SqliteConnection,
    encryptor: &Encryptor,
    id: i64,
    update: &IndexerUpdate,
    at: i64,
) -> Result<Option<IndexerRecord>, StorageError> {
    let Some(current) = row(conn, id).await? else {
        return Ok(None);
    };
    let stored_auth = EncodedAuth {
        kind: current.auth_kind.clone(),
        secret_enc: current.auth_secret_enc.clone(),
    };
    let stored = decrypt_row(encryptor, current)?;
    let next = stored.clone().with_update(update)?;
    let dial = DialEdit {
        address: stored.url != next.url || stored.auth != next.auth,
        timeout: stored.timeout_secs != next.timeout_secs,
    };
    // An untouched credential keeps its stored ciphertext.
    let encoded = if stored.auth == next.auth {
        stored_auth
    } else {
        encode_auth(encryptor, &next.auth)?
    };
    let categories = encode_categories(&next.categories)?;
    let timeout_secs = next.timeout_secs.map(encode_timeout);
    sit_out::note_edit(conn, id, at, dial).await?;
    let row = super::with_sql!(sqlx::query_as {
        IndexerRow,
        r#"UPDATE indexers
                   SET name = ?2, url = ?3, auth_kind = ?4, auth_secret_enc = ?5,
                       categories = ?6, enabled = ?7, priority = ?8, timeout_secs = ?9
                 WHERE id = ?1
               RETURNING
                   "# + indexer_row!(),
        id,
        next.name,
        next.url,
        encoded.kind,
        encoded.secret_enc,
        categories,
        next.enabled,
        next.priority,
        timeout_secs,
    })
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| decrypt_row(encryptor, row)).transpose()
}

async fn row(conn: &mut SqliteConnection, id: i64) -> Result<Option<IndexerRow>, StorageError> {
    let row = super::with_sql!(sqlx::query_as {
        IndexerRow,
        r#"SELECT
                   "# + indexer_row!() + r#"
               FROM indexers WHERE id = ?1"#,
        id,
    })
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

// [`AuthKind::None`] carries no secret, so its blob is `None`; every other kind serialises the whole enum to JSON and encrypts it.
fn encode_auth(encryptor: &Encryptor, auth: &IndexerAuth) -> Result<EncodedAuth, StorageError> {
    let kind = auth.kind().as_str().to_owned();
    let secret_enc = if auth.has_secret() {
        let plain = serde_json::to_vec(auth)?;
        Some(encryptor.encrypt(&plain)?)
    } else {
        None
    };
    Ok(EncodedAuth { kind, secret_enc })
}

// An unrecognised `auth_kind`, or a secret-bearing kind with a NULL blob, is malformed stored data.
fn decode_auth(
    encryptor: &Encryptor,
    auth_kind: &str,
    auth_secret_enc: Option<Vec<u8>>,
) -> Result<IndexerAuth, StorageError> {
    let kind = AuthKind::parse(auth_kind)
        .ok_or_else(|| StorageError::MalformedData(format!("unknown auth_kind {auth_kind:?}")))?;
    if kind == AuthKind::None {
        return Ok(IndexerAuth::None);
    }
    let blob = auth_secret_enc.ok_or_else(|| {
        StorageError::MalformedData(format!("auth_kind {auth_kind:?} has no secret blob"))
    })?;
    let plain = encryptor.decrypt(&blob)?;
    Ok(serde_json::from_slice::<IndexerAuth>(&plain)?)
}

fn decrypt_row(encryptor: &Encryptor, row: IndexerRow) -> Result<IndexerRecord, StorageError> {
    Ok(IndexerRecord {
        id: row.id,
        name: row.name,
        kind: decode_kind(row.id, &row.kind)?,
        url: row.url,
        auth: decode_auth(encryptor, &row.auth_kind, row.auth_secret_enc)?,
        categories: decode_categories(row.id, &row.categories)?,
        enabled: row.enabled,
        priority: row.priority,
        timeout_secs: decode_timeout(row.id, row.timeout_secs)?,
        created_at: row.created_at,
        last_health_check_at: row.last_health_check_at,
        sit_out: sit_out::from_columns(
            row.sit_out_cause,
            row.sit_out_since,
            row.sit_out_until,
            row.sit_out_strikes,
            row.sit_out_detail,
            row.sit_out_judge,
        )?,
    })
}

fn decode_kind(id: i64, kind: &str) -> Result<TrackerKind, StorageError> {
    TrackerKind::parse(kind).ok_or_else(|| {
        StorageError::MalformedData(format!("indexers row {id}: unknown kind {kind:?}"))
    })
}

// The column keeps the JSON array of code strings every earlier release wrote and reads.
fn encode_categories(categories: &[IndexerCategory]) -> Result<String, StorageError> {
    serde_json::to_string(
        &categories
            .iter()
            .map(|category| category.newznab_code().to_string())
            .collect::<Vec<_>>(),
    )
    .map_err(StorageError::from)
}

fn decode_categories(id: i64, stored: &str) -> Result<Vec<IndexerCategory>, StorageError> {
    serde_json::from_str::<Vec<String>>(stored)
        .map_err(StorageError::from)
        .and_then(|tokens| {
            tokens
                .iter()
                .map(|token| {
                    IndexerCategory::parse(token).ok_or_else(|| {
                        StorageError::MalformedData(format!(
                            "indexers row {id}: category {token:?}"
                        ))
                    })
                })
                .collect()
        })
}

fn encode_timeout(timeout: IndexerTimeout) -> i64 {
    i64::from(timeout.secs())
}

fn decode_timeout(id: i64, stored: Option<i64>) -> Result<Option<IndexerTimeout>, StorageError> {
    stored
        .map(|secs| {
            u32::try_from(secs)
                .ok()
                .and_then(|whole| IndexerTimeout::new(whole).ok())
                .ok_or_else(|| {
                    StorageError::MalformedData(format!("indexers row {id}: timeout_secs {secs}"))
                })
        })
        .transpose()
}

// When the stored credential is a different kind, the update is a kind CHANGE to `form_login` — there is nothing to merge from, so it is a full replace and both fields are required.
fn merge_form_login(
    stored: &IndexerAuth,
    merge: &FormLoginUpdate,
) -> Result<IndexerAuth, StorageError> {
    if let IndexerAuth::FormLogin(credential) = stored {
        let username = merge
            .username
            .clone()
            .unwrap_or_else(|| credential.username().to_owned());
        let password = merge
            .password
            .clone()
            .unwrap_or_else(|| credential.password().to_owned());
        return Ok(IndexerAuth::FormLogin(FormLoginCredential::new(
            username, password,
        )));
    }
    // The API sends both fields on a kind change, so a missing one here is a
    // contract violation.
    let (Some(username), Some(password)) = (&merge.username, &merge.password) else {
        return Err(StorageError::MalformedData(format!(
            "changing auth to form_login from {:?} requires both username and password",
            stored.kind().as_str()
        )));
    };
    Ok(IndexerAuth::FormLogin(FormLoginCredential::new(
        username.clone(),
        password.clone(),
    )))
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::num::NonZeroU32;

    use cider_core::{
        ApiKeyCredential, CaptchaCookieCredential, FormLoginCredential, IndexerAuth,
        IndexerTimeout, SessionCookieCredential, TrackerKind,
    };
    use sqlx::Row as _;

    use crate::repo::{Judge, SitOut, SitOutDetail, SourceCause};
    use crate::test_util::{self, TestStorage, storage};

    use super::{FormLoginUpdate, IndexerRecord, IndexerUpdate, NewIndexer};

    fn sample(name: &str, auth: IndexerAuth) -> NewIndexer {
        NewIndexer {
            name: name.to_owned(),
            kind: TrackerKind::Newznab,
            url: "https://indexer.example".to_owned(),
            auth,
            categories: test_util::categories(&[2040, 5040]),
            enabled: true,
            priority: 10,
            timeout_secs: None,
            created_at: 1,
        }
    }

    fn timeout(secs: u32) -> IndexerTimeout {
        IndexerTimeout::new(secs).expect("a timeout in range")
    }

    fn api_key_auth() -> IndexerAuth {
        IndexerAuth::ApiKey(ApiKeyCredential::new("super-secret-key".to_owned()))
    }

    #[tokio::test]
    async fn api_key_auth_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("api", api_key_auth()))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(api_key_auth(), loaded.auth);
        assert_eq!(test_util::categories(&[2040, 5040]), loaded.categories);
    }

    #[tokio::test]
    async fn session_cookie_auth_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let auth =
            IndexerAuth::SessionCookie(SessionCookieCredential::new("session=abc".to_owned()));
        let created = repo
            .create(&sample("cookie", auth.clone()))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(auth, loaded.auth);
    }

    #[tokio::test]
    async fn form_login_auth_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let auth = IndexerAuth::FormLogin(FormLoginCredential::new(
            "alice".to_owned(),
            "hunter2".to_owned(),
        ));
        let created = repo
            .create(&sample("form", auth.clone()))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(auth, loaded.auth);
    }

    #[tokio::test]
    async fn captcha_gated_cookie_auth_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let auth =
            IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new("cap=xyz".to_owned()));
        let created = repo
            .create(&sample("captcha", auth.clone()))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(auth, loaded.auth);
    }

    #[tokio::test]
    async fn none_auth_round_trips_with_null_secret() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("none", IndexerAuth::None))
            .await
            .expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(IndexerAuth::None, loaded.auth);

        // The blob column must be NULL for a no-auth row.
        let blob: Option<Vec<u8>> =
            sqlx::query("SELECT auth_secret_enc FROM indexers WHERE id = ?1")
                .bind(created.id)
                .map(|row: sqlx::sqlite::SqliteRow| {
                    row.get::<Option<Vec<u8>>, _>("auth_secret_enc")
                })
                .fetch_one(storage.pool().read())
                .await
                .expect("raw select");
        assert_eq!(None, blob, "none-auth must store a NULL secret blob");
    }

    #[tokio::test]
    async fn a_stored_row_of_an_unknown_kind_fails_the_read_naming_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id: i64 = sqlx::query(
            "INSERT INTO indexers
                 (name, kind, url, auth_kind, categories, enabled, priority, created_at)
             VALUES ('leftover', 'rarbg', 'https://rarbg.example', 'none', '[]', 1, 1, 1)
             RETURNING id",
        )
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
        .fetch_one(storage.pool().write())
        .await
        .expect("seed a row of a kind cider no longer has");
        let repo = storage.indexers();

        let expected = format!("malformed stored data: indexers row {id}: unknown kind \"rarbg\"");
        assert_eq!(
            (Some(expected.clone()), Some(expected)),
            (
                repo.list().await.err().map(|err| err.to_string()),
                repo.by_id(id).await.err().map(|err| err.to_string()),
            ),
            "the read fails, naming the table, the row and the stored value"
        );
    }

    #[tokio::test]
    async fn a_stored_category_that_is_not_a_code_fails_the_read_naming_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id: i64 = sqlx::query(
            "INSERT INTO indexers
                 (name, kind, url, auth_kind, categories, enabled, priority, created_at)
             VALUES ('hand-edited', 'torznab', 'https://t.example', 'none', '[\"2040\",\"x\"]', 1, 1, 1)
             RETURNING id",
        )
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
        .fetch_one(storage.pool().write())
        .await
        .expect("seed a row storing a category that is no code");
        let repo = storage.indexers();

        let expected = format!("malformed stored data: indexers row {id}: category \"x\"");
        assert_eq!(
            (Some(expected.clone()), Some(expected)),
            (
                repo.list().await.err().map(|err| err.to_string()),
                repo.by_id(id).await.err().map(|err| err.to_string()),
            ),
            "the read fails, naming the table, the row and the stored token"
        );
    }

    #[tokio::test]
    async fn a_stored_timeout_outside_its_range_fails_the_read_naming_it() {
        let mut expected = Vec::new();
        let mut read = Vec::new();
        for secs in [9_999_i64, 0, -5] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let id: i64 = sqlx::query(
                "INSERT INTO indexers
                     (name, kind, url, auth_kind, categories, enabled, priority, timeout_secs,
                      created_at)
                 VALUES ('hand-edited', 'torznab', 'https://t.example', 'none', '[\"2040\"]', 1,
                         1, ?1, 1)
                 RETURNING id",
            )
            .bind(secs)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
            .fetch_one(storage.pool().write())
            .await
            .expect("seed a row storing a timeout outside 1..=25");
            let repo = storage.indexers();
            let message = format!("malformed stored data: indexers row {id}: timeout_secs {secs}");
            expected.push((Some(message.clone()), Some(message)));
            read.push((
                repo.list().await.err().map(|err| err.to_string()),
                repo.by_id(id).await.err().map(|err| err.to_string()),
            ));
        }

        assert_eq!(
            expected, read,
            "the read fails, naming the table, the row and the stored value"
        );
    }

    #[tokio::test]
    async fn stored_auth_secret_is_ciphertext_not_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("enc", api_key_auth()))
            .await
            .expect("create");

        let blob: Vec<u8> = sqlx::query("SELECT auth_secret_enc FROM indexers WHERE id = ?1")
            .bind(created.id)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("auth_secret_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("raw select");

        assert!(
            !blob
                .windows(b"super-secret-key".len())
                .any(|w| w == b"super-secret-key"),
            "plaintext must not appear anywhere in the stored blob",
        );
    }

    #[tokio::test]
    async fn debug_redacts_secrets_on_input_and_record() {
        let input = sample("redaction", api_key_auth());
        let rendered = format!("{input:?}");
        assert!(
            !rendered.contains("super-secret-key"),
            "NewIndexer Debug leaked a secret: {rendered}"
        );

        let TestStorage { storage, dir: _dir } = storage().await;
        let created = storage.indexers().create(&input).await.expect("create");
        let rendered = format!("{created:?}");
        assert!(
            !rendered.contains("super-secret-key"),
            "IndexerRecord Debug leaked a secret: {rendered}"
        );
    }

    #[tokio::test]
    async fn list_orders_by_priority_then_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let mut low = sample("low", IndexerAuth::None);
        low.priority = 1;
        let low = repo.create(&low).await.expect("low");
        let mut high = sample("high", IndexerAuth::None);
        high.priority = 99;
        let high = repo.create(&high).await.expect("high");

        let listed = repo.list().await.expect("list");
        assert_eq!(vec![low.id, high.id], vec![listed[0].id, listed[1].id]);
    }

    #[test]
    fn a_record_sits_out_while_its_run_holds() {
        let run = |cause| {
            SitOut::new(
                cause,
                50,
                200,
                NonZeroU32::MIN,
                SitOutDetail::new("x"),
                Judge::Search,
            )
            .expect("a run")
        };
        let record = |sit_out| IndexerRecord {
            sit_out,
            ..unsaved(sample("t", IndexerAuth::None))
        };

        assert_eq!(
            [false, true, false, true],
            [
                record(None).sits_out_default_search(100),
                record(Some(run(SourceCause::RateLimited))).sits_out_default_search(199),
                record(Some(run(SourceCause::RateLimited))).sits_out_default_search(200),
                record(Some(run(SourceCause::Unreachable))).sits_out_default_search(10_000),
            ],
            "a rate limit sits out until its until; a refusal until a probe ends it",
        );
    }

    #[tokio::test]
    async fn an_enabled_indexer_counts_even_with_stored_values_that_do_not_decode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let mut disabled = sample("disabled", IndexerAuth::None);
        disabled.enabled = false;

        let none = repo.any_enabled().await.expect("any enabled");
        repo.create(&disabled).await.expect("create");
        let only_disabled = repo.any_enabled().await.expect("any enabled");
        let enabled = repo
            .create(&sample("enabled", IndexerAuth::None))
            .await
            .expect("create");
        sqlx::query(
            "UPDATE indexers
                SET sit_out_cause = 'failed', sit_out_since = 1, sit_out_until = 2,
                    sit_out_strikes = 5000000000, sit_out_detail = 'd', sit_out_judge = 'search'
              WHERE id = ?1",
        )
        .bind(enabled.id)
        .execute(storage.pool().write())
        .await
        .expect("more strikes than a run counts are stored");
        let unreadable = repo.any_enabled().await.expect("any enabled");

        assert_eq!(
            (false, false, true, true),
            (
                none,
                only_disabled,
                unreadable,
                repo.by_id(enabled.id).await.is_err()
            ),
            "none and a disabled one are no enabled indexer; an enabled one is, though its row \
             does not decode",
        );
    }

    #[tokio::test]
    async fn timeout_secs_round_trips_and_updates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        // Default is NULL (client default).
        let mut input = sample("timeout", IndexerAuth::None);
        input.timeout_secs = Some(timeout(25));
        let created = repo.create(&input).await.expect("create");
        assert_eq!(Some(timeout(25)), created.timeout_secs);
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some(timeout(25)), loaded.timeout_secs);

        // A None update keeps the stored value.
        let kept = repo
            .update(
                created.id,
                &IndexerUpdate {
                    priority: Some(3),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some(timeout(25)), kept.timeout_secs);

        // A supplied value sets it.
        let set = repo
            .update(
                created.id,
                &IndexerUpdate {
                    timeout_secs: Some(timeout(12)),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some(timeout(12)), set.timeout_secs);
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("d", IndexerAuth::None))
            .await
            .expect("create");
        repo.delete(created.id).await.expect("delete");
        assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
    }

    #[tokio::test]
    async fn update_with_none_auth_keeps_the_stored_auth() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("keep", api_key_auth()))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    name: Some("renamed".to_owned()),
                    priority: Some(42),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!("renamed", updated.name);
        assert_eq!(42, updated.priority);
        // None auth: credential untouched.
        assert_eq!(api_key_auth(), updated.auth);
    }

    #[tokio::test]
    async fn update_with_some_auth_replaces_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("rotate", api_key_auth()))
            .await
            .expect("create");
        let rotated = IndexerAuth::ApiKey(ApiKeyCredential::new("rotated-key".to_owned()));
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    auth: Some(rotated.clone()),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(rotated, updated.auth);
        // Round-trips through the DB with the rotated value.
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(rotated, loaded.auth);
    }

    fn form_login_auth(user: &str, pass: &str) -> IndexerAuth {
        IndexerAuth::FormLogin(FormLoginCredential::new(user.to_owned(), pass.to_owned()))
    }

    #[tokio::test]
    async fn form_login_merge_password_only_keeps_username() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("fl", form_login_auth("alice", "old-pw")))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    form_login_merge: Some(FormLoginUpdate {
                        username: None,
                        password: Some("new-pw".to_owned()),
                    }),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        // Password rotated, username preserved (never blanked).
        assert_eq!(form_login_auth("alice", "new-pw"), updated.auth);
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(form_login_auth("alice", "new-pw"), loaded.auth);
    }

    #[tokio::test]
    async fn form_login_merge_username_only_keeps_password() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("fl2", form_login_auth("alice", "secret-pw")))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    form_login_merge: Some(FormLoginUpdate {
                        username: Some("bob".to_owned()),
                        password: None,
                    }),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        // Username changed, password preserved (never blanked).
        assert_eq!(form_login_auth("bob", "secret-pw"), updated.auth);
    }

    #[tokio::test]
    async fn changing_auth_to_form_login_replaces_with_both_fields() {
        // Kind change from api_key TO form_login: there is nothing to merge
        // from, so both fields are supplied and the credential is replaced.
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("switch", api_key_auth()))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    form_login_merge: Some(FormLoginUpdate {
                        username: Some("carol".to_owned()),
                        password: Some("pw".to_owned()),
                    }),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(form_login_auth("carol", "pw"), updated.auth);
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(form_login_auth("carol", "pw"), loaded.auth);
    }

    #[tokio::test]
    async fn changing_auth_to_form_login_requires_both_fields() {
        // A kind change with a missing field has nothing to merge from, so it is
        // a contract violation (the client always sends both on a kind change).
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("wrong", api_key_auth()))
            .await
            .expect("create");
        let result = repo
            .update(
                created.id,
                &IndexerUpdate {
                    form_login_merge: Some(FormLoginUpdate {
                        password: Some("x".to_owned()),
                        ..FormLoginUpdate::default()
                    }),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await;
        assert!(
            matches!(result, Err(crate::error::StorageError::MalformedData(_))),
            "changing to form_login without both fields is a contract violation"
        );
    }

    #[tokio::test]
    async fn update_can_replace_auth_with_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("drop-auth", api_key_auth()))
            .await
            .expect("create");
        let updated = repo
            .update(
                created.id,
                &IndexerUpdate {
                    auth: Some(IndexerAuth::None),
                    ..IndexerUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(IndexerAuth::None, updated.auth);
    }

    #[tokio::test]
    async fn update_missing_row_returns_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let result = repo
            .update(9_999, &IndexerUpdate::default(), 1_000)
            .await
            .expect("update");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn update_debug_redacts_rotated_secret() {
        let update = IndexerUpdate {
            auth: Some(api_key_auth()),
            ..IndexerUpdate::default()
        };
        let rendered = format!("{update:?}");
        assert!(
            !rendered.contains("super-secret-key"),
            "IndexerUpdate Debug leaked a secret: {rendered}"
        );
    }

    #[test]
    fn form_login_update_debug_redacts_the_password() {
        let update = FormLoginUpdate {
            username: Some("alice".to_owned()),
            password: Some("new-pw".to_owned()),
        };
        assert_eq!(
            r#"FormLoginUpdate { username: Some("alice"), password: Some("<redacted>") }"#,
            format!("{update:?}"),
        );
    }

    #[tokio::test]
    async fn with_update_is_the_row_update_would_store() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let created = repo
            .create(&sample("fl", form_login_auth("alice", "old-pw")))
            .await
            .expect("create");
        let update = IndexerUpdate {
            name: Some("renamed".to_owned()),
            url: Some("https://moved.example".to_owned()),
            form_login_merge: Some(FormLoginUpdate {
                username: None,
                password: Some("new-pw".to_owned()),
            }),
            categories: Some(test_util::categories(&[2040])),
            enabled: Some(false),
            priority: Some(3),
            timeout_secs: Some(timeout(20)),
            ..IndexerUpdate::default()
        };

        let unsaved = created.clone().with_update(&update).expect("with_update");
        let stored = repo
            .update(created.id, &update, 1_000)
            .await
            .expect("update")
            .expect("some");

        assert_eq!(stored, unsaved);
    }

    #[tokio::test]
    async fn with_update_is_the_row_update_would_store_for_credential_changes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.indexers();
        let cases = [
            (
                "replaced credential on a moved host",
                IndexerUpdate {
                    url: Some("https://moved.example".to_owned()),
                    auth: Some(form_login_auth("bob", "fresh-pw")),
                    ..IndexerUpdate::default()
                },
            ),
            (
                "kind change to form_login",
                IndexerUpdate {
                    form_login_merge: Some(FormLoginUpdate {
                        username: Some("carol".to_owned()),
                        password: Some("carol-pw".to_owned()),
                    }),
                    ..IndexerUpdate::default()
                },
            ),
            (
                "credential removed",
                IndexerUpdate {
                    auth: Some(IndexerAuth::None),
                    ..IndexerUpdate::default()
                },
            ),
        ];
        for (case, update) in cases {
            let created = repo
                .create(&sample(case, api_key_auth()))
                .await
                .expect("create");

            let unsaved = created.clone().with_update(&update).expect("with_update");
            let stored = repo
                .update(created.id, &update, 1_000)
                .await
                .expect("update")
                .expect("some");

            assert_eq!(stored, unsaved, "{case}");
        }
    }

    #[test]
    fn with_update_keeps_every_omitted_field() {
        let record = sample("kept", api_key_auth());
        let unchanged = unsaved(record.clone())
            .with_update(&IndexerUpdate::default())
            .expect("with_update");

        assert_eq!(unsaved(record), unchanged);
    }

    #[test]
    fn with_update_refuses_a_form_login_kind_change_missing_a_field() {
        let result = unsaved(sample("wrong", api_key_auth())).with_update(&IndexerUpdate {
            form_login_merge: Some(FormLoginUpdate {
                password: Some("x".to_owned()),
                ..FormLoginUpdate::default()
            }),
            ..IndexerUpdate::default()
        });

        assert!(
            matches!(result, Err(crate::error::StorageError::MalformedData(_))),
            "the same contract violation update() refuses: {result:?}"
        );
    }

    fn unsaved(new: NewIndexer) -> IndexerRecord {
        IndexerRecord {
            id: 0,
            name: new.name,
            kind: new.kind,
            url: new.url,
            auth: new.auth,
            categories: new.categories,
            enabled: new.enabled,
            priority: new.priority,
            timeout_secs: new.timeout_secs,
            created_at: new.created_at,
            last_health_check_at: None,
            sit_out: None,
        }
    }
}
