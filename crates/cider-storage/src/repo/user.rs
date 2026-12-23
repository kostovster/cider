//! User account persistence.

use cider_core::Role;
use sqlx::{SqliteConnection, SqliteExecutor};

use crate::error::StorageError;
use crate::pool::Pool;
use crate::repo::api_key::{self, ApiKeyRecord};
use crate::repo::session::delete_sessions_of;

/// The password hash on an account `ciderd apikey` makes to own API keys: no
/// password ever verifies against it, so the account never signs in.
pub const KEY_OWNER_PASSWORD_HASH: &str = "!apikey-owner-no-login";

/// A row of the `users` table. Pure DTO — public fields per the DTO
/// exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Unique login name.
    pub username: String,
    pub password_hash: String,
    pub role: Role,
    /// Creation time, Unix seconds, supplied by the caller.
    pub created_at: i64,
    /// Last successful login, Unix seconds, or `None` if never.
    pub last_login_at: Option<i64>,
}

/// The portal-profile projection of a `users` row.
///
/// Carries the identity fields the request portal's `/me` surface returns,
/// including the columns [`UserRecord`] omits (`email`, `thumb_url`,
/// `auto_approve`). Pure DTO — public fields per the DTO exception to
/// *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserProfile {
    /// Surrogate primary key.
    pub id: i64,
    /// Unique login name.
    pub username: String,
    pub role: Role,
    /// Account email, or `None` when unset.
    pub email: Option<String>,
    /// Avatar URL, or `None` when unset.
    pub thumb_url: Option<String>,
    /// Whether this user's requests are auto-approved.
    pub auto_approve: bool,
    /// Whether this is a service account: one `ciderd apikey` made to own API
    /// keys.
    pub service_account: bool,
}

/// Outcome of [`UserRepo::delete_guarded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserDeletion {
    /// The user row was deleted — it owned no keys, or the caller confirmed the
    /// cascade.
    Deleted,
    /// The delete was refused; the user owns this many API keys that a confirmed
    /// delete would cascade-revoke.
    BlockedByKeys(i64),
    /// The delete was refused; the user is the only credentialed admin.
    LastAdmin,
}

/// The fields [`UserRepo::update_guarded`] changes; a `None` field keeps its
/// stored value. A new password hash also revokes the user's sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserUpdate {
    pub username: Option<String>,
    pub role: Option<Role>,
    pub password_hash: Option<String>,
    pub auto_approve: Option<bool>,
}

/// Outcome of [`UserRepo::update_guarded`]. Every refusal changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserUpdateOutcome {
    /// Every given field was applied.
    Updated,
    /// No user has the id.
    NotFound,
    /// The update would demote the only credentialed admin.
    LastAdmin,
    /// The update would demote an admin who owns these API keys, oldest first;
    /// they must be revoked first.
    OwnsApiKeys(Vec<ApiKeyRecord>),
    /// Another user already has this login name.
    UsernameTaken(String),
}

fn refuse_blank(username: &str) -> Result<(), StorageError> {
    if username.trim().is_empty() {
        return Err(StorageError::BlankUsername);
    }
    Ok(())
}

/// Persistence for the `users` table. Borrows the pool for the call's
/// duration so it is zero-alloc to construct.
#[derive(Debug)]
pub struct UserRepo<'a> {
    pool: &'a Pool,
}

impl<'a> UserRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a user and return the stored row (including its assigned id).
    ///
    /// # Errors
    /// Returns [`StorageError::BlankUsername`] on a blank `username`,
    /// [`StorageError::AlreadyExists`] on a duplicate one (a 409 at the API) or
    /// [`StorageError::Query`] on any other query failure.
    pub async fn create(
        &self,
        username: &str,
        password_hash: &str,
        role: Role,
        created_at: i64,
    ) -> Result<UserRecord, StorageError> {
        refuse_blank(username)?;
        let stored_role = role.as_str();
        let row = sqlx::query_as!(
            UserRow,
            r#"INSERT INTO users (username, password_hash, role, created_at)
               VALUES (?1, ?2, ?3, ?4)
               RETURNING
                   id AS "id!: i64",
                   username,
                   password_hash,
                   role,
                   created_at AS "created_at!: i64",
                   last_login_at AS "last_login_at?: i64""#,
            username,
            password_hash,
            stored_role,
            created_at,
        )
        .fetch_one(self.pool.write())
        .await
        .map_err(|err| super::convert::write_error(err, &format!("username '{username}'")))?;
        Ok(row.with_role(role))
    }

    /// Fetch a user by id, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] for a stored role outside the two.
    pub async fn by_id(&self, id: i64) -> Result<Option<UserRecord>, StorageError> {
        let row = sqlx::query_as!(
            UserRow,
            r#"SELECT
                   id AS "id!: i64",
                   username,
                   password_hash,
                   role,
                   created_at AS "created_at!: i64",
                   last_login_at AS "last_login_at?: i64"
               FROM users WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(UserRow::decode).transpose()
    }

    /// Fetch a user's portal profile by id, or `None` if absent. Projects the
    /// `email` / `thumb_url` / `auto_approve` columns [`Self::by_id`] omits, for
    /// the request portal's `/me` surface.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] for a stored role outside the two.
    pub async fn profile_by_id(&self, id: i64) -> Result<Option<UserProfile>, StorageError> {
        let row = sqlx::query_as!(
            UserProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   username,
                   role,
                   email AS "email?: String",
                   thumb_url AS "thumb_url?: String",
                   auto_approve AS "auto_approve!: bool",
                   password_hash = ?2 AS "service_account!: bool"
               FROM users WHERE id = ?1"#,
            id,
            KEY_OWNER_PASSWORD_HASH,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(UserProfileRow::decode).transpose()
    }

    /// Fetch a user by username, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] for a stored role outside the two.
    pub async fn by_username(&self, username: &str) -> Result<Option<UserRecord>, StorageError> {
        let row = sqlx::query_as!(
            UserRow,
            r#"SELECT
                   id AS "id!: i64",
                   username,
                   password_hash,
                   role,
                   created_at AS "created_at!: i64",
                   last_login_at AS "last_login_at?: i64"
               FROM users WHERE username = ?1"#,
            username,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(UserRow::decode).transpose()
    }

    /// Record a successful login at `at` (Unix seconds).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn touch_last_login(&self, id: i64, at: i64) -> Result<(), StorageError> {
        sqlx::query!("UPDATE users SET last_login_at = ?2 WHERE id = ?1", id, at)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// Delete a user by id. Cascades to its sessions and api keys.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM users WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    /// Delete a user by id, cascading its sessions and keys, in one write
    /// transaction with its guards: the only credentialed admin is kept
    /// ([`UserDeletion::LastAdmin`]), and so is a user owning API keys unless
    /// `revoke_keys` ([`UserDeletion::BlockedByKeys`]). An unknown id reports
    /// [`UserDeletion::Deleted`].
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn delete_guarded(
        &self,
        id: i64,
        revoke_keys: bool,
    ) -> Result<UserDeletion, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        if credentialed_admin_ids(&mut *tx).await? == [id] {
            return Ok(UserDeletion::LastAdmin);
        }
        let count = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!: i64" FROM api_keys WHERE user_id = ?1"#,
            id,
        )
        .fetch_one(&mut *tx)
        .await?;
        if count > 0 && !revoke_keys {
            return Ok(UserDeletion::BlockedByKeys(count));
        }
        sqlx::query!("DELETE FROM users WHERE id = ?1", id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(UserDeletion::Deleted)
    }

    /// Apply `update` to user `id` in one write transaction, all of it or none:
    /// demoting the only credentialed admin or an admin who owns API keys, and
    /// taking another user's login name, are refused. A new password hash
    /// revokes the user's sessions in the same transaction.
    ///
    /// # Errors
    /// [`StorageError::BlankUsername`] on a blank new login name, else a failed
    /// query or a stored role outside the two.
    pub async fn update_guarded(
        &self,
        id: i64,
        update: &UserUpdate,
    ) -> Result<UserUpdateOutcome, StorageError> {
        if let Some(username) = &update.username {
            refuse_blank(username)?;
        }
        let mut tx = self.pool.begin_immediate().await?;
        let Some(stored) = sqlx::query_scalar!("SELECT role FROM users WHERE id = ?1", id)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(UserUpdateOutcome::NotFound);
        };
        let role = decode_role(id, &stored)?;
        if let Some(refusal) = demotion_refusal(&mut tx, id, role, update.role).await? {
            return Ok(refusal);
        }
        if let Some(username) = update.username.as_deref() {
            let renamed =
                sqlx::query!("UPDATE users SET username = ?2 WHERE id = ?1", id, username)
                    .execute(&mut *tx)
                    .await;
            if let Err(err) = renamed {
                if super::convert::is_unique_violation(&err) {
                    return Ok(UserUpdateOutcome::UsernameTaken(username.to_owned()));
                }
                return Err(StorageError::from(err));
            }
        }
        if let Some(new_role) = update.role.map(Role::as_str) {
            sqlx::query!("UPDATE users SET role = ?2 WHERE id = ?1", id, new_role)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(password_hash) = update.password_hash.as_deref() {
            sqlx::query!(
                "UPDATE users SET password_hash = ?2 WHERE id = ?1",
                id,
                password_hash,
            )
            .execute(&mut *tx)
            .await?;
            delete_sessions_of(&mut *tx, id).await?;
        }
        if let Some(auto_approve) = update.auto_approve {
            sqlx::query!(
                "UPDATE users SET auto_approve = ?2 WHERE id = ?1",
                id,
                auto_approve,
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(UserUpdateOutcome::Updated)
    }

    /// List every user's admin-surface profile, oldest first — the projection the
    /// `GET /api/users` admin list returns. Carries `auto_approve` (the trust
    /// control the admin toggles) and never the password hash.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] for a stored role outside the two.
    pub async fn list(&self) -> Result<Vec<UserProfile>, StorageError> {
        let rows = sqlx::query_as!(
            UserProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   username,
                   role,
                   email AS "email?: String",
                   thumb_url AS "thumb_url?: String",
                   auto_approve AS "auto_approve!: bool",
                   password_hash = ?1 AS "service_account!: bool"
               FROM users ORDER BY id"#,
            KEY_OWNER_PASSWORD_HASH,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(UserProfileRow::decode).collect()
    }

    /// Whether a *credentialed* admin exists: a row with `role = 'admin'` whose
    /// `password_hash` is a real argon2 PHC string (starts with `$argon2`). This
    /// is the pinned first-run bootstrap gate predicate — a soak-state
    /// sentinel admin (non-argon2 placeholder hash) does NOT satisfy it, so the
    /// gate stays open until a real password admin is created.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn credentialed_admin_exists(&self) -> Result<bool, StorageError> {
        Ok(!credentialed_admin_ids(self.pool.read()).await?.is_empty())
    }

    /// Replace a user's password hash.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn set_password(&self, id: i64, password_hash: &str) -> Result<(), StorageError> {
        sqlx::query!(
            "UPDATE users SET password_hash = ?2 WHERE id = ?1",
            id,
            password_hash,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }
}

struct UserRow {
    id: i64,
    username: String,
    password_hash: String,
    role: String,
    created_at: i64,
    last_login_at: Option<i64>,
}

impl UserRow {
    fn decode(self) -> Result<UserRecord, StorageError> {
        decode_role(self.id, &self.role).map(|role| self.with_role(role))
    }

    fn with_role(self, role: Role) -> UserRecord {
        UserRecord {
            id: self.id,
            username: self.username,
            password_hash: self.password_hash,
            role,
            created_at: self.created_at,
            last_login_at: self.last_login_at,
        }
    }
}

struct UserProfileRow {
    id: i64,
    username: String,
    role: String,
    email: Option<String>,
    thumb_url: Option<String>,
    auto_approve: bool,
    service_account: bool,
}

impl UserProfileRow {
    fn decode(self) -> Result<UserProfile, StorageError> {
        Ok(UserProfile {
            role: decode_role(self.id, &self.role)?,
            id: self.id,
            username: self.username,
            email: self.email,
            thumb_url: self.thumb_url,
            auto_approve: self.auto_approve,
            service_account: self.service_account,
        })
    }
}

fn decode_role(id: i64, role: &str) -> Result<Role, StorageError> {
    Role::parse(role).ok_or_else(|| {
        StorageError::MalformedData(format!("users row {id} holds unknown role {role:?}"))
    })
}

async fn demotion_refusal(
    conn: &mut SqliteConnection,
    id: i64,
    stored: Role,
    requested: Option<Role>,
) -> Result<Option<UserUpdateOutcome>, StorageError> {
    if stored != Role::Admin || requested.is_none_or(|role| role == Role::Admin) {
        return Ok(None);
    }
    let refusal = if credentialed_admin_ids(&mut *conn).await? == [id] {
        Some(UserUpdateOutcome::LastAdmin)
    } else {
        let keys = api_key::keys_of(&mut *conn, id).await?;
        (!keys.is_empty()).then_some(UserUpdateOutcome::OwnsApiKeys(keys))
    };
    Ok(refusal)
}

// The bootstrap gate's predicate: an admin with a real argon2 hash. Removing
// the last one would reopen first-run bootstrap.
async fn credentialed_admin_ids<'e>(
    executor: impl SqliteExecutor<'e>,
) -> Result<Vec<i64>, StorageError> {
    let ids = sqlx::query_scalar!(
        r#"SELECT id AS "id!: i64" FROM users
           WHERE role = ?1 AND password_hash LIKE '$argon2%'
           ORDER BY id"#,
        Role::Admin.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids)
}

#[cfg(test)]
mod test;
