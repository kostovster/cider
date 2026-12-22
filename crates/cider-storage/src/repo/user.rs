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
    /// Returns [`StorageError::BlankUsername`] on a blank new login name,
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] for a stored role outside the two.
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{KEY_OWNER_PASSWORD_HASH, Role, UserUpdate, UserUpdateOutcome};
    use crate::pool::contention::{self, run_against_a_held_write_lock};
    use crate::test_util::{TestStorage, storage};

    #[tokio::test]
    async fn create_then_round_trips_by_id_and_username() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let created = users
            .create("alice", "hash-a", Role::Admin, 1_000)
            .await
            .expect("create");

        let by_id = users.by_id(created.id).await.expect("by_id").expect("some");
        let by_username = users
            .by_username("alice")
            .await
            .expect("by_username")
            .expect("some");

        assert_eq!(created, by_id);
        assert_eq!(created, by_username);
        assert_eq!("alice", created.username);
        assert_eq!(Role::Admin, created.role);
        assert_eq!(1_000, created.created_at);
        assert_eq!(None, created.last_login_at);
    }

    #[tokio::test]
    async fn a_stored_role_outside_the_check_reads_as_malformed_data() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let pool = storage.pool();
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(pool.write())
            .await
            .expect("the CHECK is lifted");
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO users (username, password_hash, role, created_at)
             VALUES ('root', 'h', 'superuser', 1) RETURNING id",
        )
        .fetch_one(pool.write())
        .await
        .expect("a row outside the CHECK is written");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(pool.write())
            .await
            .expect("the CHECK is restored");

        let read = storage
            .users()
            .by_id(id)
            .await
            .map_err(|err| err.to_string());

        assert_eq!(
            Err(format!(
                "malformed stored data: users row {id} holds unknown role \"superuser\""
            )),
            read,
            "a stored role is decoded once, and an unknown one fails the read",
        );
    }

    #[tokio::test]
    async fn profiles_mark_only_the_key_owners_as_service_accounts() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let person = users
            .create(
                "person",
                "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA",
                Role::User,
                1,
            )
            .await
            .expect("a password account is created");
        // Migration 0046 folds request-portal users in with this hash: no
        // password yet, but a household member, not a service account.
        let household = users
            .create("plex-household", "!plex-migrated-no-login", Role::User, 1)
            .await
            .expect("a migrated household member is created");
        let machine = users
            .create("apikey-admin", KEY_OWNER_PASSWORD_HASH, Role::Admin, 1)
            .await
            .expect("a key owner is created");

        let listed: Vec<(i64, bool)> = users
            .list()
            .await
            .expect("the users list reads")
            .into_iter()
            .map(|profile| (profile.id, profile.service_account))
            .collect();
        assert_eq!(
            vec![
                (person.id, false),
                (household.id, false),
                (machine.id, true)
            ],
            listed,
            "only the key owner lists as a service account",
        );
        let profile = users
            .profile_by_id(household.id)
            .await
            .expect("the household member's profile reads")
            .expect("the household member's profile exists");
        assert!(
            !profile.service_account,
            "a migrated household member is not a service account",
        );
        let profile = users
            .profile_by_id(machine.id)
            .await
            .expect("the key owner's profile reads")
            .expect("the key owner's profile exists");
        assert!(
            profile.service_account,
            "the key owner is a service account"
        );
    }

    #[tokio::test]
    async fn duplicate_username_is_an_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        users
            .create("bob", "hash-b", Role::User, 1)
            .await
            .expect("first create");
        let dup = users.create("bob", "hash-b2", Role::User, 2).await;
        assert!(dup.is_err(), "duplicate username must violate UNIQUE");
    }

    #[tokio::test]
    async fn touch_last_login_updates_the_field() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let created = users.create("c", "h", Role::User, 1).await.expect("create");
        users
            .touch_last_login(created.id, 4_242)
            .await
            .expect("touch");
        let reloaded = users.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some(4_242), reloaded.last_login_at);
    }

    #[tokio::test]
    async fn delete_removes_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let created = users.create("d", "h", Role::User, 1).await.expect("create");
        users.delete(created.id).await.expect("delete");
        assert_eq!(None, users.by_id(created.id).await.expect("by_id"));
    }

    #[tokio::test]
    async fn delete_guarded_blocks_a_key_owner_without_confirmation() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let owner = users
            .create("k", "h", Role::Admin, 1)
            .await
            .expect("create");
        storage
            .api_keys()
            .create(owner.id, "op", "h-op", "cdr_op", 1)
            .await
            .expect("key");
        let outcome = users
            .delete_guarded(owner.id, false)
            .await
            .expect("guarded");
        assert_eq!(super::UserDeletion::BlockedByKeys(1), outcome);
        assert!(
            users.by_id(owner.id).await.expect("by_id").is_some(),
            "a blocked delete must leave the user in place",
        );
        assert_eq!(
            1,
            storage
                .api_keys()
                .list_for_user(owner.id)
                .await
                .expect("keys")
                .len(),
            "a blocked delete must leave the keys in place",
        );
    }

    #[tokio::test]
    async fn delete_guarded_with_confirmation_deletes_and_cascades_keys() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let owner = users
            .create("k", "h", Role::Admin, 1)
            .await
            .expect("create");
        storage
            .api_keys()
            .create(owner.id, "op", "h-op", "cdr_op", 1)
            .await
            .expect("key");
        let outcome = users.delete_guarded(owner.id, true).await.expect("guarded");
        assert_eq!(super::UserDeletion::Deleted, outcome);
        assert!(users.by_id(owner.id).await.expect("by_id").is_none());
        assert!(
            storage
                .api_keys()
                .list_for_user(owner.id)
                .await
                .expect("keys")
                .is_empty(),
            "the cascade must revoke the owner's keys",
        );
    }

    #[tokio::test]
    async fn delete_guarded_deletes_a_keyless_user_without_confirmation() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let user = users.create("k", "h", Role::User, 1).await.expect("create");
        let outcome = users.delete_guarded(user.id, false).await.expect("guarded");
        assert_eq!(super::UserDeletion::Deleted, outcome);
        assert!(users.by_id(user.id).await.expect("by_id").is_none());
    }

    #[tokio::test]
    async fn update_guarded_refuses_to_demote_an_admin_who_owns_api_keys() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        users
            .create("ivan", "h", Role::Admin, 1)
            .await
            .expect("an admin who stays");
        let owner = users
            .create("ops", "h", Role::Admin, 1)
            .await
            .expect("an admin who owns a key");
        let key = storage
            .api_keys()
            .create(owner.id, "automation", "h-automation", "ck_auto", 1)
            .await
            .expect("key");

        let outcome = users
            .update_guarded(owner.id, &demotion())
            .await
            .expect("guarded");
        let role = users
            .by_id(owner.id)
            .await
            .expect("by_id")
            .expect("the owner exists")
            .role;
        let preflight = crate::migrate::preflight_api_keys_admin_only(storage.pool())
            .await
            .map_err(|err| err.to_string());

        assert_eq!(
            (
                UserUpdateOutcome::OwnsApiKeys(vec![key]),
                Role::Admin,
                Ok(())
            ),
            (outcome, role, preflight),
            "a key owner's demotion is refused, so the next boot's preflight still passes",
        );
    }

    #[tokio::test]
    async fn update_guarded_sees_a_key_a_concurrent_writer_adds_before_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        users
            .create("ivan", "h", Role::Admin, 1)
            .await
            .expect("an admin who stays");
        let owner = users
            .create("ops", "h", Role::Admin, 1)
            .await
            .expect("an admin about to own a key");
        let mut held = contention::hold_write_lock(storage.pool()).await;
        let key_id: i64 = sqlx::query_scalar(
            "INSERT INTO api_keys (user_id, name, key_hash, prefix, created_at)
             VALUES (?1, 'automation', 'h-automation', 'ck_auto', 1) RETURNING id",
        )
        .bind(owner.id)
        .fetch_one(&mut *held.holder)
        .await
        .expect("a key is added under the held writer");

        let outcome = held.run(users.update_guarded(owner.id, &demotion())).await;
        let key = storage
            .api_keys()
            .by_id(key_id)
            .await
            .expect("by_id")
            .expect("the committed key exists");
        let role = users
            .by_id(owner.id)
            .await
            .expect("by_id")
            .expect("the owner exists")
            .role;

        assert_eq!(
            (UserUpdateOutcome::OwnsApiKeys(vec![key]), Role::Admin),
            (outcome, role),
            "the demotion waits for the writer, then sees the key it committed",
        );
    }

    #[tokio::test]
    async fn update_guarded_demotes_a_keyless_admin_while_another_admin_owns_keys() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let owner = users
            .create("ops", "h", Role::Admin, 1)
            .await
            .expect("an admin who owns a key");
        storage
            .api_keys()
            .create(owner.id, "automation", "h-automation", "ck_auto", 1)
            .await
            .expect("key");
        let keyless = users
            .create("maria", "h", Role::Admin, 1)
            .await
            .expect("an admin who owns no key");

        let outcome = users
            .update_guarded(keyless.id, &demotion())
            .await
            .expect("guarded");
        let role = users
            .by_id(keyless.id)
            .await
            .expect("by_id")
            .expect("the demoted admin exists")
            .role;

        assert_eq!(
            (UserUpdateOutcome::Updated, Role::User),
            (outcome, role),
            "a keyless admin is demoted even while another admin owns keys",
        );
    }

    #[tokio::test]
    async fn update_guarded_keeps_a_key_owners_other_edits_when_its_role_stays_admin() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let owner = users
            .create("ops", "h", Role::Admin, 1)
            .await
            .expect("an admin who owns a key");
        storage
            .api_keys()
            .create(owner.id, "automation", "h-automation", "ck_auto", 1)
            .await
            .expect("key");

        let outcome = users
            .update_guarded(
                owner.id,
                &UserUpdate {
                    username: Some("ops2".to_owned()),
                    role: Some(Role::Admin),
                    ..UserUpdate::default()
                },
            )
            .await
            .expect("guarded");
        let stored = users
            .by_id(owner.id)
            .await
            .expect("by_id")
            .expect("the owner exists");

        assert_eq!(
            (UserUpdateOutcome::Updated, "ops2", Role::Admin),
            (outcome, stored.username.as_str(), stored.role),
            "a PATCH that names the owner's own role is not a demotion",
        );
    }

    #[tokio::test]
    async fn delete_guarded_waits_out_a_concurrent_writer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let users = storage.users();
        let user = users.create("k", "h", Role::User, 1).await.expect("create");
        let outcome =
            run_against_a_held_write_lock(storage.pool(), users.delete_guarded(user.id, false))
                .await;
        assert_eq!(super::UserDeletion::Deleted, outcome);
        assert!(users.by_id(user.id).await.expect("by_id").is_none());
    }

    fn demotion() -> UserUpdate {
        UserUpdate {
            role: Some(Role::User),
            ..UserUpdate::default()
        }
    }
}
