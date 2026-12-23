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
mod test;
