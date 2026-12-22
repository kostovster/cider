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
    /// A `None` field leaves its column unchanged and a `Some` replaces it; a
    /// `None` password keeps the stored secret. An update that enables a
    /// disabled client restarts the stall clock of its open grabs at `at`. A
    /// new address or credential leaves the client with no health until cider
    /// reads it there. An slskd's new address and key reach its indexer too.
    ///
    /// # Errors
    /// Returns [`StorageError::Crypto`] if encryption fails,
    /// [`StorageError::MalformedData`] if a stored row is inconsistent,
    /// [`StorageError::SlskdTaken`] if the new address is another slskd's, or
    /// [`StorageError::Query`] on any query failure; nothing is written then.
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
/// Those of [`DownloadClientRepo::create`].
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
/// Those of [`DownloadClientRepo::update`], but for an slskd's.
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        ClientVerdict, DownloadClientRecord, DownloadClientUpdate, NewDownloadClient,
        PathMappingPair, UnreadRun,
    };
    use crate::error::StorageError;
    use crate::repo::{GrabbedBy, NewGrab};
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, storage};
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus, Health};
    use sqlx::Row as _;

    fn sample(name: &str) -> NewDownloadClient {
        NewDownloadClient {
            name: name.to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://127.0.0.1:8080".to_owned(),
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("hunter2".to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        }
    }

    #[tokio::test]
    async fn debug_redacts_password_on_input_and_record() {
        let input = sample("redaction");
        let rendered = format!("{input:?}");
        assert!(
            !rendered.contains("hunter2"),
            "NewDownloadClient Debug leaked the password: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));

        let TestStorage { storage, dir: _dir } = storage().await;
        let created = storage
            .download_clients()
            .create(&input)
            .await
            .expect("create");
        let rendered = format!("{created:?}");
        assert!(
            !rendered.contains("hunter2"),
            "DownloadClientRecord Debug leaked the password: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn a_stored_row_of_an_unknown_kind_or_auth_kind_fails_the_read_naming_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let mut expected = Vec::new();
        let mut read = Vec::new();
        for (kind, auth_kind, wrong) in [
            ("transmission", "subnet", "kind \"transmission\""),
            ("qbittorrent", "kerberos", "auth_kind \"kerberos\""),
        ] {
            let id: i64 = sqlx::query(
                "INSERT INTO download_clients (name, kind, url, auth_kind, enabled, created_at)
                 VALUES ('leftover', ?1, 'http://127.0.0.1:8080', ?2, 1, 1)
                 RETURNING id",
            )
            .bind(kind)
            .bind(auth_kind)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
            .fetch_one(storage.pool().write())
            .await
            .expect("seed a row cider cannot read");
            let error = Some(format!(
                "malformed stored data: download_clients row {id}: unknown {wrong}"
            ));
            expected.push((error.clone(), error));
            read.push((
                repo.by_id(id).await.err().map(|err| err.to_string()),
                repo.list().await.err().map(|err| err.to_string()),
            ));
            sqlx::query("DELETE FROM download_clients WHERE id = ?1")
                .bind(id)
                .execute(storage.pool().write())
                .await
                .expect("clear the seeded row");
        }

        assert_eq!(
            expected, read,
            "each read fails, naming the table, the row and the stored value"
        );
    }

    #[tokio::test]
    async fn a_stored_health_naming_no_verdict_fails_the_read_naming_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("bogus")).await.expect("create");
        sqlx::query("UPDATE download_clients SET health = 'bogus' WHERE id = ?1")
            .bind(created.id)
            .execute(storage.pool().write())
            .await
            .expect("store a health cider never writes");
        let error = Some(format!(
            "malformed stored data: download_clients row {}: unknown health \"bogus\"",
            created.id
        ));

        assert_eq!(
            (error.clone(), error),
            (
                repo.by_id(created.id)
                    .await
                    .err()
                    .map(|err| err.to_string()),
                repo.list().await.err().map(|err| err.to_string()),
            ),
            "each read fails, naming the row and the stored health"
        );
    }

    #[tokio::test]
    async fn create_then_round_trips_by_id_with_plaintext_password() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("qbit")).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!(Some("hunter2".to_owned()), loaded.password);
        assert_eq!(Some("admin".to_owned()), loaded.username);
    }

    #[tokio::test]
    async fn stored_password_column_is_ciphertext_not_plaintext() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("enc")).await.expect("create");

        let raw: Vec<u8> = sqlx::query("SELECT password_enc FROM download_clients WHERE id = ?1")
            .bind(created.id)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("password_enc"))
            .fetch_one(storage.pool().read())
            .await
            .expect("raw select");

        assert_ne!(
            b"hunter2".as_slice(),
            raw.as_slice(),
            "password column must be encrypted, not plaintext",
        );
        assert!(
            !raw.windows(b"hunter2".len()).any(|w| w == b"hunter2"),
            "plaintext must not appear anywhere in the stored blob",
        );
    }

    #[tokio::test]
    async fn subnet_client_round_trips_with_none_password() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let client = NewDownloadClient {
            name: "subnet".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: "http://127.0.0.1:8080".to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: 1,
        };
        let created = repo.create(&client).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(None, loaded.password);
        assert_eq!(None, loaded.username);
        assert_eq!(DownloadClientAuthKind::Subnet, loaded.auth_kind);
    }

    #[tokio::test]
    async fn downloads_dir_round_trips_and_updates() {
        use super::DownloadClientUpdate;
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let mut input = sample("dldir");
        input.downloads_dir = Some("/mnt/host/downloads".to_owned());
        let created = repo.create(&input).await.expect("create");
        assert_eq!(
            Some("/mnt/host/downloads".to_owned()),
            created.downloads_dir
        );

        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some("/mnt/host/downloads".to_owned()), loaded.downloads_dir);

        let updated = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    downloads_dir: Some("/mnt/host/music".to_owned()),
                    ..Default::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some("/mnt/host/music".to_owned()), updated.downloads_dir);

        let default_client = repo.create(&sample("nodir")).await.expect("create");
        assert_eq!(None, default_client.downloads_dir);
    }

    #[tokio::test]
    async fn path_mappings_round_trip_through_storage() {
        use super::PathMappingPair;
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let mut input = sample("mapped");
        input.path_mappings = vec![
            PathMappingPair {
                remote: "/downloads".to_owned(),
                local: "/mnt/host/downloads".to_owned(),
            },
            PathMappingPair {
                remote: "/downloads/tv".to_owned(),
                local: "/mnt/host/tv".to_owned(),
            },
        ];
        let created = repo.create(&input).await.expect("create");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(input.path_mappings, loaded.path_mappings);
    }

    #[tokio::test]
    async fn default_path_mappings_are_empty() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("default-map")).await.expect("create");
        assert!(
            created.path_mappings.is_empty(),
            "a client created with no mappings round-trips as empty",
        );
    }

    #[tokio::test]
    async fn update_replaces_path_mappings_and_none_keeps_them() {
        use super::{DownloadClientUpdate, PathMappingPair};
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("upd-map")).await.expect("create");
        let mappings = vec![PathMappingPair {
            remote: "/downloads".to_owned(),
            local: "/host".to_owned(),
        }];
        let updated = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    path_mappings: Some(mappings.clone()),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(mappings, updated.path_mappings);
        // A None path_mappings on a later PATCH leaves the stored set intact.
        let kept = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    name: Some("renamed".to_owned()),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(mappings, kept.path_mappings);
    }

    #[tokio::test]
    async fn list_returns_every_client_oldest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let first = repo.create(&sample("a")).await.expect("a");
        let second = repo.create(&sample("b")).await.expect("b");
        let listed = repo.list().await.expect("list");
        assert_eq!(vec![first, second], listed);
    }

    #[tokio::test]
    async fn enabled_returns_only_enabled_rows_lowest_id_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let first = repo.create(&sample("a")).await.expect("a");
        repo.create(&NewDownloadClient {
            enabled: false,
            ..sample("off")
        })
        .await
        .expect("off");
        let unhealthy = repo.create(&sample("c")).await.expect("c");
        repo.update_health(
            unhealthy.id,
            &ClientVerdict::Unread {
                reason: "refused".to_owned(),
            },
            5,
        )
        .await
        .expect("health");
        let unhealthy = repo
            .by_id(unhealthy.id)
            .await
            .expect("by_id")
            .expect("the row");

        assert_eq!(
            vec![first, unhealthy],
            repo.enabled().await.expect("enabled"),
            "the disabled row is left out; the one stored unhealthy is kept",
        );
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("d")).await.expect("create");
        repo.delete(created.id).await.expect("delete");
        assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
    }

    #[tokio::test]
    async fn a_disabling_update_writes_while_the_client_has_open_grabs_and_leaves_them_open() {
        use super::{DownloadClientRecord, DownloadClientUpdate};
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("busy")).await.expect("create");
        record_open_grab(&storage, created.id, "h-1").await;
        record_open_grab(&storage, created.id, "h-2").await;

        let result = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    name: Some("renamed".to_owned()),
                    enabled: Some(false),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await;

        let expected = DownloadClientRecord {
            name: "renamed".to_owned(),
            enabled: false,
            ..created
        };
        assert!(
            matches!(&result, Ok(Some(record)) if *record == expected),
            "the disable writes every field it carries: {result:?}"
        );
        let open = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .len();
        assert_eq!(2, open, "the disable leaves the client's grabs open");
    }

    #[tokio::test]
    async fn delete_is_refused_while_the_client_has_open_grabs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("busy")).await.expect("create");
        record_open_grab(&storage, created.id, "h-1").await;

        let result = repo.delete(created.id).await;

        assert!(
            matches!(result, Err(StorageError::OpenGrabs(1))),
            "the delete is refused with the open-grab count: {result:?}"
        );
        let stored = repo.by_id(created.id).await.expect("by_id");
        assert_eq!(Some(created), stored, "a refused delete keeps the row");
    }

    #[tokio::test]
    async fn an_update_that_does_not_disable_a_busy_client_writes() {
        use super::{DownloadClientRecord, DownloadClientUpdate};
        let cases = [
            (true, None),
            (true, Some(true)),
            (false, Some(true)),
            (false, Some(false)),
            (false, None),
        ];
        for (was_enabled, enabled) in cases {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.download_clients();
            let created = repo
                .create(&NewDownloadClient {
                    enabled: was_enabled,
                    ..sample("busy")
                })
                .await
                .expect("create");
            record_open_grab(&storage, created.id, "h-1").await;

            let updated = repo
                .update(
                    created.id,
                    &DownloadClientUpdate {
                        name: Some("renamed".to_owned()),
                        enabled,
                        ..DownloadClientUpdate::default()
                    },
                    1_000,
                )
                .await;

            let expected = DownloadClientRecord {
                name: "renamed".to_owned(),
                enabled: enabled.unwrap_or(was_enabled),
                ..created
            };
            assert!(
                matches!(&updated, Ok(Some(record)) if *record == expected),
                "enabled {was_enabled} -> {enabled:?} writes past the open grab: {updated:?}"
            );
        }
    }

    #[tokio::test]
    async fn deleting_a_disabled_client_is_refused_by_its_open_grabs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo
            .create(&NewDownloadClient {
                enabled: false,
                ..sample("parked")
            })
            .await
            .expect("create");
        record_open_grab(&storage, created.id, "h-1").await;

        let id = created.id;

        let result = repo.delete(id).await;

        assert!(
            matches!(result, Err(StorageError::OpenGrabs(1))),
            "a deleted client's grabs would retire as removed, so its delete is refused: \
             {result:?}"
        );
        assert_eq!(Some(created), repo.by_id(id).await.expect("by_id"));
    }

    #[tokio::test]
    async fn a_delete_ignoring_open_grabs_removes_a_busy_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("busy")).await.expect("create");
        record_open_grab(&storage, created.id, "h-1").await;

        repo.delete_ignoring_open_grabs(created.id)
            .await
            .expect("delete");

        assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
    }

    #[tokio::test]
    async fn a_new_client_has_no_recorded_health() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("fresh")).await.expect("create");
        assert_eq!(None, created.last_health_check_at);
        assert_eq!(None, created.health);
        assert_eq!(None, created.last_error);
    }

    fn unread(reason: &str) -> ClientVerdict {
        ClientVerdict::Unread {
            reason: reason.to_owned(),
        }
    }

    fn faulty(reason: &str) -> ClientVerdict {
        ClientVerdict::Faulty {
            reason: reason.to_owned(),
        }
    }

    fn silent(since: i64, checked_at: i64) -> UnreadRun {
        UnreadRun {
            since,
            checked_at,
            reason: "no answer".to_owned(),
        }
    }

    fn healthy_at(created: &DownloadClientRecord, at: i64) -> DownloadClientRecord {
        DownloadClientRecord {
            last_health_check_at: Some(at),
            health: Some(Health::Healthy),
            last_error: None,
            unread_since: None,
            ..created.clone()
        }
    }

    fn unhealthy_at(
        created: &DownloadClientRecord,
        at: i64,
        reason: &str,
        unread_since: Option<i64>,
    ) -> DownloadClientRecord {
        DownloadClientRecord {
            last_health_check_at: Some(at),
            health: Some(Health::Unhealthy),
            last_error: Some(reason.to_owned()),
            unread_since,
            ..created.clone()
        }
    }

    #[tokio::test]
    async fn an_unread_client_is_unhealthy_since_its_first_failed_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("dead")).await.expect("create");

        let first = repo.note_unread(created.id, &silent(100, 160)).await;
        let again = repo.note_unread(created.id, &silent(162, 222)).await;

        assert!(
            matches!((&first, &again), (Ok(true), Ok(false))),
            "an outage is written once: {first:?}, {again:?}"
        );
        assert_eq!(
            Some(unhealthy_at(&created, 160, "no answer", Some(100))),
            repo.by_id(created.id).await.expect("by_id"),
            "the client is unhealthy since its first failed read"
        );
    }

    #[tokio::test]
    async fn answering_clears_an_unread_verdict_and_an_unprobed_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let new = repo.create(&sample("new")).await.expect("create");
        let back = repo.create(&sample("back")).await.expect("create");
        repo.note_unread(back.id, &silent(100, 160))
            .await
            .expect("the outage is written");

        let mut answered = Vec::new();
        for client in [&new, &back, &new, &back] {
            answered.push(
                repo.note_answered(client.id, 200)
                    .await
                    .expect("the read is noted"),
            );
        }

        assert_eq!(
            (
                vec![true, true, false, false],
                vec![healthy_at(&new, 200), healthy_at(&back, 200)],
            ),
            (answered, repo.list().await.expect("list")),
            "a new client and one that answers again are healthy; a healthy one is not \
             written again"
        );
    }

    #[tokio::test]
    async fn answering_leaves_a_fault_a_test_found() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("offline")).await.expect("create");
        repo.update_health(created.id, &faulty("off the network"), 100)
            .await
            .expect("the Test is stored");

        let written = repo
            .note_answered(created.id, 200)
            .await
            .expect("the read is noted");

        assert_eq!(
            (
                false,
                Some(unhealthy_at(&created, 100, "off the network", None))
            ),
            (written, repo.by_id(created.id).await.expect("by_id")),
            "a readable queue does not disprove what a Test found"
        );
    }

    #[tokio::test]
    async fn a_test_with_no_answer_keeps_when_the_silence_began() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let tested_first = repo.create(&sample("tested first")).await.expect("create");
        let silent_first = repo.create(&sample("silent first")).await.expect("create");
        repo.note_unread(silent_first.id, &silent(100, 160))
            .await
            .expect("the outage is written");

        for client in [&tested_first, &silent_first] {
            repo.update_health(client.id, &unread("timed out"), 300)
                .await
                .expect("the Test is stored");
        }

        assert_eq!(
            vec![
                unhealthy_at(&tested_first, 300, "timed out", Some(300)),
                unhealthy_at(&silent_first, 300, "timed out", Some(100)),
            ],
            repo.list().await.expect("list"),
            "a Test starts a silence, and keeps the start of one under way"
        );
    }

    #[tokio::test]
    async fn a_test_that_got_an_answer_ends_the_silence() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let passed = repo.create(&sample("passed")).await.expect("create");
        let faulted = repo.create(&sample("faulted")).await.expect("create");
        for client in [&passed, &faulted] {
            repo.note_unread(client.id, &silent(100, 160))
                .await
                .expect("the outage is written");
        }

        repo.update_health(passed.id, &ClientVerdict::Healthy, 300)
            .await
            .expect("the Test is stored");
        repo.update_health(faulted.id, &faulty("too old"), 300)
            .await
            .expect("the Test is stored");

        assert_eq!(
            vec![
                healthy_at(&passed, 300),
                unhealthy_at(&faulted, 300, "too old", None),
            ],
            repo.list().await.expect("list"),
            "either answer ends the silence"
        );
    }

    #[tokio::test]
    async fn noting_a_disabled_client_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo
            .create(&NewDownloadClient {
                enabled: false,
                ..sample("off")
            })
            .await
            .expect("create");

        let written = repo
            .note_unread(created.id, &silent(100, 160))
            .await
            .expect("the note runs");

        assert_eq!(
            (false, Some(created.clone())),
            (written, repo.by_id(created.id).await.expect("by_id")),
            "a client switched off meanwhile is no outage"
        );
    }

    #[tokio::test]
    async fn update_with_none_password_keeps_the_stored_password() {
        use super::DownloadClientUpdate;
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("keep")).await.expect("create");
        let updated = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    name: Some("renamed".to_owned()),
                    enabled: Some(false),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!("renamed", updated.name);
        assert!(!updated.enabled);
        assert_eq!(Some("hunter2".to_owned()), updated.password);
        assert_eq!(Some("admin".to_owned()), updated.username);
    }

    #[tokio::test]
    async fn update_with_some_password_rotates_it() {
        use super::DownloadClientUpdate;
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("rotate")).await.expect("create");
        let updated = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    password: Some("rotated-pw".to_owned()),
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await
            .expect("update")
            .expect("some");
        assert_eq!(Some("rotated-pw".to_owned()), updated.password);
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some("rotated-pw".to_owned()), loaded.password);
    }

    #[tokio::test]
    async fn update_missing_row_returns_none() {
        use super::DownloadClientUpdate;
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let result = repo
            .update(9_999, &DownloadClientUpdate::default(), 1_000)
            .await
            .expect("update");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn update_debug_redacts_rotated_password() {
        use super::DownloadClientUpdate;
        let update = DownloadClientUpdate {
            password: Some("hunter2".to_owned()),
            ..DownloadClientUpdate::default()
        };
        let rendered = format!("{update:?}");
        assert!(
            !rendered.contains("hunter2"),
            "DownloadClientUpdate Debug leaked the password: {rendered}"
        );
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn with_update_is_the_row_update_would_store() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo.create(&sample("qbit")).await.expect("create");
        let update = DownloadClientUpdate {
            name: Some("renamed".to_owned()),
            url: Some("http://127.0.0.1:9090".to_owned()),
            username: Some("root".to_owned()),
            path_mappings: Some(vec![PathMappingPair {
                remote: "/downloads".to_owned(),
                local: "/srv/downloads".to_owned(),
            }]),
            downloads_dir: Some("/srv/downloads".to_owned()),
            enabled: Some(false),
            ..DownloadClientUpdate::default()
        };

        let unsaved = created.clone().with_update(&update);
        let stored = repo
            .update(created.id, &update, 1_000)
            .await
            .expect("update")
            .expect("some");

        assert_eq!(stored, unsaved);
        assert_eq!(
            Some("hunter2"),
            unsaved.password.as_deref(),
            "an omitted password keeps the stored one"
        );
    }

    #[tokio::test]
    async fn with_update_is_the_row_update_would_store_for_credential_changes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let cases = [
            (
                "rotated password",
                DownloadClientUpdate {
                    password: Some("rotated".to_owned()),
                    ..DownloadClientUpdate::default()
                },
            ),
            (
                "switch to subnet",
                DownloadClientUpdate {
                    auth_kind: Some(DownloadClientAuthKind::Subnet),
                    ..DownloadClientUpdate::default()
                },
            ),
            (
                "new login on a moved host",
                DownloadClientUpdate {
                    url: Some("http://127.0.0.1:9090".to_owned()),
                    auth_kind: Some(DownloadClientAuthKind::Password),
                    username: Some("root".to_owned()),
                    password: Some("fresh".to_owned()),
                    ..DownloadClientUpdate::default()
                },
            ),
        ];
        for (case, update) in cases {
            let created = repo.create(&sample(case)).await.expect("create");

            let unsaved = created.clone().with_update(&update);
            let stored = repo
                .update(created.id, &update, 1_000)
                .await
                .expect("update")
                .expect("some");

            assert_eq!(stored, unsaved, "{case}");
        }
    }

    async fn record_open_grab(storage: &Storage, client_id: i64, external_id: &str) {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("rid-{external_id}"),
                title: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
                indexer: None,
                download_client: client_id,
                external_id: Some(external_id.to_owned()),
                target: None,
                media_target: None,
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 1,
            })
            .await
            .expect("record grab");
    }
}
