//! Download-client configuration persistence.
//!
//! The `password` secret is encrypted at rest:
//! [`DownloadClientRepo`] holds an [`Encryptor`], encrypts the password on
//! write into the `password_enc` BLOB column, and decrypts it on read.
//! Callers pass and receive plaintext and never touch ciphertext.

use std::fmt;

use cider_common::config::SECRET_DISPLAY;
use cider_common::crypto::Encryptor;
use cider_core::{DownloadClientAuthKind, DownloadClientKind, Health};
use serde::{Deserialize, Serialize};
use sqlx::{Executor, Sqlite, SqliteConnection};

use crate::error::StorageError;
use crate::pool::Pool;

use super::grab_history;
use super::optional_secret;
use super::slskd::{self, SharedEdit, SlskdHalf};

/// One remote (container) → local (host) download-path prefix translation, as
/// persisted in the `path_mappings` JSON column.
///
/// Pure data-transfer type — the *Encapsulate struct data* DTO exception
/// applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMappingPair {
    /// The path prefix the download client reports (container view).
    pub remote: String,
    /// The path prefix cider reads from on the host.
    pub local: String,
}

/// A configured download client with its password in plaintext.
///
/// Pure DTO — public fields per the DTO exception to *Encapsulate struct
/// data* — but `password` only ever holds decrypted plaintext; the
/// ciphertext lives in the DB and never escapes the repo.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadClientRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen label.
    pub name: String,
    /// Which adapter serves it.
    pub kind: DownloadClientKind,
    /// Base URL of the client's Web API.
    pub url: String,
    /// How it authenticates.
    pub auth_kind: DownloadClientAuthKind,
    /// Username, or `None` when `auth_kind` is `subnet`.
    pub username: Option<String>,
    /// Decrypted password, or `None` when `auth_kind` is `subnet`.
    pub password: Option<String>,
    /// Remote → local download-path translations. Empty is a pure no-op.
    pub path_mappings: Vec<PathMappingPair>,
    /// Configured downloads directory, or `None`. Required for a Soulseek
    /// client: the reconstruction joins a completed folder name onto it to
    /// rebuild `content_path`.
    pub downloads_dir: Option<String>,
    /// Whether the import loop uses this client.
    pub enabled: bool,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// When the verdict below was last written, Unix seconds, or `None` before
    /// the first.
    pub last_health_check_at: Option<i64>,
    /// The last verdict, or `None` before cider first read the client.
    pub health: Option<Health>,
    /// Why the client is unhealthy, or `None`.
    pub last_error: Option<String>,
    /// Since when cider cannot read its queue, Unix seconds, or `None` while
    /// it can. Set only on an unhealthy client.
    pub unread_since: Option<i64>,
}

impl fmt::Debug for DownloadClientRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadClientRecord")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("auth_kind", &self.auth_kind)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .field("path_mappings", &self.path_mappings)
            .field("downloads_dir", &self.downloads_dir)
            .field("enabled", &self.enabled)
            .field("created_at", &self.created_at)
            .field("last_health_check_at", &self.last_health_check_at)
            .field("health", &self.health)
            .field("last_error", &self.last_error)
            .field("unread_since", &self.unread_since)
            .finish()
    }
}

impl DownloadClientRecord {
    /// This record as [`DownloadClientRepo::update`] would store it after
    /// `update`, computed without touching the database, so a caller can probe
    /// edited settings before they are saved. The health columns are left as
    /// they are.
    ///
    /// Like `update`, an omitted password keeps the stored one even when
    /// `update` changes the URL. A caller that dials the result must first
    /// refuse sending a stored secret to a changed host.
    #[must_use]
    pub fn with_update(self, update: &DownloadClientUpdate) -> Self {
        let DownloadClientUpdate {
            name,
            url,
            auth_kind,
            username,
            password,
            path_mappings,
            downloads_dir,
            enabled,
        } = update;
        Self {
            name: name.clone().unwrap_or(self.name),
            url: url.clone().unwrap_or(self.url),
            auth_kind: auth_kind.unwrap_or(self.auth_kind),
            username: username.clone().or(self.username),
            password: password.clone().or(self.password),
            path_mappings: path_mappings.clone().unwrap_or(self.path_mappings),
            downloads_dir: downloads_dir.clone().or(self.downloads_dir),
            enabled: enabled.unwrap_or(self.enabled),
            ..self
        }
    }
}

/// What a look at a download client found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientVerdict {
    /// It answers as it should.
    Healthy,
    /// cider cannot read its queue.
    Unread {
        /// Why, for the operator.
        reason: String,
    },
    /// It answers, with a fault that reading its queue does not show.
    Faulty {
        /// The fault, for the operator.
        reason: String,
    },
}

/// An unbroken run of failed reads of one client's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadRun {
    /// When the first of them failed, Unix seconds.
    pub since: i64,
    /// When the newest of them failed, Unix seconds.
    pub checked_at: i64,
    /// Why the newest failed, for the operator.
    pub reason: String,
}

/// Input to [`DownloadClientRepo::create`]. Carries the plaintext password;
/// the repo encrypts it before it reaches the database.
#[derive(Clone, PartialEq, Eq)]
pub struct NewDownloadClient {
    /// Operator-chosen label.
    pub name: String,
    /// Which adapter serves it.
    pub kind: DownloadClientKind,
    /// Base URL of the client's Web API.
    pub url: String,
    /// How it authenticates.
    pub auth_kind: DownloadClientAuthKind,
    /// Username, or `None` when `auth_kind` is `subnet`.
    pub username: Option<String>,
    /// Plaintext password, or `None` when `auth_kind` is `subnet`.
    pub password: Option<String>,
    /// Remote → local download-path translations. Empty is a pure no-op.
    pub path_mappings: Vec<PathMappingPair>,
    /// Configured downloads directory, or `None`. Required for a Soulseek
    /// client: the reconstruction joins a completed folder name onto it to
    /// rebuild `content_path`.
    pub downloads_dir: Option<String>,
    /// Whether the import loop uses this client.
    pub enabled: bool,
    /// Creation time, Unix seconds.
    pub created_at: i64,
}

impl fmt::Debug for NewDownloadClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewDownloadClient")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("auth_kind", &self.auth_kind)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .field("path_mappings", &self.path_mappings)
            .field("downloads_dir", &self.downloads_dir)
            .field("enabled", &self.enabled)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Partial update for [`DownloadClientRepo::update`] (PATCH semantics).
///
/// Every field is optional: a `None` non-secret field leaves the stored
/// column unchanged; a `Some` replaces it. A `None` `password` keeps the
/// stored secret; a `Some` rotates it to the new plaintext. There is no
/// "clear the password" operation; clearing is a delete-and-recreate.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct DownloadClientUpdate {
    /// New display name, or `None` to leave unchanged.
    pub name: Option<String>,
    /// New Web API URL, or `None` to leave unchanged.
    pub url: Option<String>,
    /// New auth kind, or `None` to leave unchanged.
    pub auth_kind: Option<DownloadClientAuthKind>,
    /// New username, or `None` to leave unchanged.
    pub username: Option<String>,
    /// New plaintext password to rotate to, or `None` to keep the stored one.
    pub password: Option<String>,
    /// New path-mapping set to replace the stored one, or `None` to leave it
    /// unchanged. An empty `Some(vec![])` clears the mappings.
    pub path_mappings: Option<Vec<PathMappingPair>>,
    /// New downloads directory, or `None` to leave unchanged.
    pub downloads_dir: Option<String>,
    /// New enabled flag, or `None` to leave unchanged.
    pub enabled: Option<bool>,
}

impl fmt::Debug for DownloadClientUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadClientUpdate")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("auth_kind", &self.auth_kind)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| SECRET_DISPLAY))
            .field("path_mappings", &self.path_mappings)
            .field("downloads_dir", &self.downloads_dir)
            .field("enabled", &self.enabled)
            .finish()
    }
}

struct DownloadClientRow {
    id: i64,
    name: String,
    kind: String,
    url: String,
    auth_kind: String,
    username: Option<String>,
    password_enc: Option<Vec<u8>>,
    path_mappings: String,
    downloads_dir: Option<String>,
    enabled: bool,
    created_at: i64,
    last_health_check_at: Option<i64>,
    health: Option<String>,
    last_error: Option<String>,
    unread_since: Option<i64>,
}

// `DownloadClientRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! download_client_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   name,
                   kind,
                   url,
                   auth_kind,
                   username AS "username?: String",
                   password_enc AS "password_enc?: Vec<u8>",
                   path_mappings AS "path_mappings!: String",
                   enabled AS "enabled!: bool",
                   created_at AS "created_at!: i64",
                   downloads_dir AS "downloads_dir?: String",
                   last_health_check_at AS "last_health_check_at?: i64",
                   health AS "health?: String",
                   last_error AS "last_error?: String",
                   unread_since AS "unread_since?: i64""#
        ] $($rest)*)
    };
}

/// Persistence for the `download_clients` table. Holds the [`Encryptor`] so
/// `password_enc` is transparently encrypted on write and decrypted on
/// read.
pub struct DownloadClientRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> DownloadClientRepo<'a> {
    /// Bind a repo to `pool` and `encryptor`.
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Insert a download client and return the stored row with its password
    /// decrypted. Of an slskd that is its client alone, without its source.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if encryption fails, or
    /// [`StorageError::Query`] on any query failure.
    pub async fn create(
        &self,
        client: &NewDownloadClient,
    ) -> Result<DownloadClientRecord, StorageError> {
        insert(self.pool.write(), self.encryptor, client).await
    }

    /// Fetch a download client by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if the stored password cannot be
    /// decoded, or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<DownloadClientRecord>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            DownloadClientRow,
            r#"SELECT
                   "# + download_client_row!() + r#"
               FROM download_clients WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(|row| decrypt_row(self.encryptor, row)).transpose()
    }

    /// List every download client, oldest first.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<DownloadClientRecord>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            DownloadClientRow,
            r#"SELECT
                   "# + download_client_row!() + r#"
               FROM download_clients ORDER BY id"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| decrypt_row(self.encryptor, row))
            .collect()
    }

    /// List every enabled download client, oldest first, whatever its stored
    /// health.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn enabled(&self) -> Result<Vec<DownloadClientRecord>, StorageError> {
        self.list().await.map(|records| {
            records
                .into_iter()
                .filter(|record| record.enabled)
                .collect()
        })
    }

    /// Apply a partial update and return the stored row with its password
    /// decrypted, or `None` if no row has `id`.
    ///
    /// Enabling a disabled client restarts its open grabs' stall clock at `at`;
    /// a new address or credential clears its health. An slskd's new address
    /// and key reach its indexer too.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] if the new address is another slskd's, or a
    /// crypto, decode or query failure; nothing is written then.
    pub async fn update(
        &self,
        id: i64,
        update: &DownloadClientUpdate,
        at: i64,
    ) -> Result<Option<DownloadClientRecord>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let Some(current) = row(&mut tx, id).await? else {
            return Ok(None);
        };
        if decode_kind(id, &current.kind)? == DownloadClientKind::Soulseek {
            let edit = SharedEdit {
                from: &current.url,
                to: update.url.as_deref(),
                key: update.password.as_deref(),
            };
            slskd::carry(&mut tx, self.encryptor, SlskdHalf::Client, edit, at).await?;
        }
        let written = write(&mut tx, self.encryptor, id, update, at).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// Delete a download client by id, refused while any grab recorded against
    /// `id` is still open, whether or not the client is enabled.
    ///
    /// # Errors
    /// Returns [`StorageError::OpenGrabs`] with the open-grab count when the
    /// client has open grabs, or [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        self.remove(id, OpenGrabGuard::Refuse).await
    }

    /// Delete a download client by id, whatever its open grabs.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_ignoring_open_grabs(&self, id: i64) -> Result<(), StorageError> {
        self.remove(id, OpenGrabGuard::Ignore).await
    }

    async fn remove(&self, id: i64, guard: OpenGrabGuard) -> Result<(), StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        if guard == OpenGrabGuard::Refuse {
            refuse_open_grabs(&mut tx, id).await?;
        }
        sqlx::query!("DELETE FROM download_clients WHERE id = ?1", id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await.map_err(StorageError::from)
    }

    /// Record what a Test, or the client itself, showed at `at`. An unread
    /// client keeps when its silence began, or starts it at `at`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn update_health(
        &self,
        id: i64,
        verdict: &ClientVerdict,
        at: i64,
    ) -> Result<(), StorageError> {
        let (health, reason, unread) = match verdict {
            ClientVerdict::Healthy => (Health::Healthy, None, false),
            ClientVerdict::Unread { reason } => (Health::Unhealthy, Some(reason), true),
            ClientVerdict::Faulty { reason } => (Health::Unhealthy, Some(reason), false),
        };
        sqlx::query!(
            "UPDATE download_clients
                SET last_health_check_at = ?2, health = ?3, last_error = ?4,
                    unread_since = CASE WHEN ?5 THEN COALESCE(unread_since, ?2) END
              WHERE id = ?1",
            id,
            at,
            health.as_str(),
            reason,
            unread,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Record that cider cannot read an enabled client's queue; whether
    /// anything was written, which an outage already recorded and a disabled
    /// client leave undone.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn note_unread(&self, id: i64, run: &UnreadRun) -> Result<bool, StorageError> {
        let written = sqlx::query!(
            "UPDATE download_clients
                SET last_health_check_at = ?2, health = ?3, last_error = ?4, unread_since = ?5
              WHERE id = ?1 AND enabled AND unread_since IS NULL",
            id,
            run.checked_at,
            Health::Unhealthy.as_str(),
            run.reason,
            run.since,
        )
        .execute(self.pool.write())
        .await?;
        Ok(0 < written.rows_affected())
    }

    /// Record that a client's queue was read at `at`, which ends an outage and
    /// makes a client never read healthy; whether anything was written. A
    /// fault only a Test finds stays.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn note_answered(&self, id: i64, at: i64) -> Result<bool, StorageError> {
        let written = sqlx::query!(
            "UPDATE download_clients
                SET last_health_check_at = ?2, health = ?3, last_error = NULL, unread_since = NULL
              WHERE id = ?1 AND (unread_since IS NOT NULL OR health IS NULL)",
            id,
            at,
            Health::Healthy.as_str(),
        )
        .execute(self.pool.write())
        .await?;
        Ok(0 < written.rows_affected())
    }
}

/// Insert `client` on the caller's executor, its password encrypted.
///
/// # Errors
/// [`StorageError::Crypto`] if encryption fails, [`StorageError::Query`] on a
/// query failure.
pub async fn insert<'executor, E>(
    executor: E,
    encryptor: &Encryptor,
    client: &NewDownloadClient,
) -> Result<DownloadClientRecord, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let password_enc = optional_secret::encrypt(encryptor, client.password.as_deref())?;
    let path_mappings = encode_mappings(&client.path_mappings)?;
    let row = super::with_sql!(sqlx::query_as {
        DownloadClientRow,
        r#"INSERT INTO download_clients
                   (name, kind, url, auth_kind, username, password_enc,
                    path_mappings, enabled, created_at, downloads_dir)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
               RETURNING
                   "# + download_client_row!(),
        client.name,
        client.kind.as_str(),
        client.url,
        client.auth_kind.as_str(),
        client.username,
        password_enc,
        path_mappings,
        client.enabled,
        client.created_at,
        client.downloads_dir,
    })
    .fetch_one(executor)
    .await?;
    decrypt_row(encryptor, row)
}

/// Write `update` to download client `id` alone, on the caller's transaction,
/// with what its grabs and its health owe the change; `None` when no row has
/// `id`.
///
/// # Errors
/// A crypto, decode or query failure.
pub async fn write(
    conn: &mut SqliteConnection,
    encryptor: &Encryptor,
    id: i64,
    update: &DownloadClientUpdate,
    at: i64,
) -> Result<Option<DownloadClientRecord>, StorageError> {
    let Some(current) = row(conn, id).await? else {
        return Ok(None);
    };
    let stored_password = current.password_enc.clone();
    let stored = decrypt_row(encryptor, current)?;
    let next = stored.clone().with_update(update);
    // Nothing read this client's queue while it was disabled, so its grabs'
    // progress stamps are stale.
    if !stored.enabled && next.enabled {
        grab_history::restart_waiting_for_client(conn, id, at).await?;
    }
    // An untouched password keeps its stored ciphertext.
    let password_enc = if stored.password == next.password {
        stored_password
    } else {
        optional_secret::encrypt(encryptor, next.password.as_deref())?
    };
    // What was found of the client at its old address says nothing of the new.
    let unread = stored.url != next.url
        || stored.auth_kind != next.auth_kind
        || stored.username != next.username
        || stored.password != next.password;
    let auth_kind = next.auth_kind.as_str();
    let path_mappings = encode_mappings(&next.path_mappings)?;
    let row = super::with_sql!(sqlx::query_as {
        DownloadClientRow,
        r#"UPDATE download_clients
                   SET name = ?2, url = ?3, auth_kind = ?4, username = ?5,
                       password_enc = ?6, path_mappings = ?7,
                       enabled = ?8, downloads_dir = ?9,
                       last_health_check_at = CASE WHEN ?10 THEN NULL ELSE last_health_check_at END,
                       health = CASE WHEN ?10 THEN NULL ELSE health END,
                       last_error = CASE WHEN ?10 THEN NULL ELSE last_error END,
                       unread_since = CASE WHEN ?10 THEN NULL ELSE unread_since END
                 WHERE id = ?1
               RETURNING
                   "# + download_client_row!(),
        id,
        next.name,
        next.url,
        auth_kind,
        next.username,
        password_enc,
        path_mappings,
        next.enabled,
        next.downloads_dir,
        unread,
    })
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|row| decrypt_row(encryptor, row)).transpose()
}

fn decrypt_row(
    encryptor: &Encryptor,
    row: DownloadClientRow,
) -> Result<DownloadClientRecord, StorageError> {
    Ok(DownloadClientRecord {
        id: row.id,
        name: row.name,
        kind: decode_kind(row.id, &row.kind)?,
        url: row.url,
        auth_kind: DownloadClientAuthKind::parse(&row.auth_kind)
            .ok_or_else(|| unknown(row.id, "auth_kind", &row.auth_kind))?,
        username: row.username,
        password: optional_secret::decrypt(encryptor, row.password_enc)?,
        path_mappings: decode_mappings(&row.path_mappings)?,
        downloads_dir: row.downloads_dir,
        enabled: row.enabled,
        created_at: row.created_at,
        last_health_check_at: row.last_health_check_at,
        health: row
            .health
            .map(|word| Health::parse(&word).ok_or_else(|| unknown(row.id, "health", &word)))
            .transpose()?,
        last_error: row.last_error,
        unread_since: row.unread_since,
    })
}

fn decode_kind(id: i64, kind: &str) -> Result<DownloadClientKind, StorageError> {
    DownloadClientKind::parse(kind).ok_or_else(|| unknown(id, "kind", kind))
}

fn unknown(id: i64, column: &str, value: &str) -> StorageError {
    StorageError::MalformedData(format!(
        "download_clients row {id}: unknown {column} {value:?}"
    ))
}

async fn row(
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<Option<DownloadClientRow>, StorageError> {
    let row = super::with_sql!(sqlx::query_as {
        DownloadClientRow,
        r#"SELECT
                   "# + download_client_row!() + r#"
               FROM download_clients WHERE id = ?1"#,
        id,
    })
    .fetch_optional(conn)
    .await?;
    Ok(row)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenGrabGuard {
    Refuse,
    Ignore,
}

// Refuse a write that would take download client `id` out of reconcile's view while it still has open grabs, reading the count on the write's own transaction connection.
async fn refuse_open_grabs(conn: &mut SqliteConnection, id: i64) -> Result<(), StorageError> {
    let open = grab_history::count_open_for_client(conn, id).await?;
    if open == 0 {
        Ok(())
    } else {
        Err(StorageError::OpenGrabs(open))
    }
}

fn encode_mappings(mappings: &[PathMappingPair]) -> Result<String, StorageError> {
    serde_json::to_string(mappings).map_err(StorageError::from)
}

fn decode_mappings(raw: &str) -> Result<Vec<PathMappingPair>, StorageError> {
    serde_json::from_str(raw).map_err(StorageError::from)
}

#[cfg(test)]
mod test;
