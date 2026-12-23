//! Migration runner.
//!
//! Wraps `sqlx::migrate!()` to embed the SQL files under
//! `crates/cider-storage/migrations/` into the compiled binary.
//! Migrations apply on `ciderd` startup; failure is fatal; once a migration is
//! merged it is frozen.

use cider_core::Role;

use crate::error::StorageError;
use crate::pool::Pool;

/// Embedded migrator. The path is resolved at compile time relative to
/// this crate's manifest dir.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Apply every embedded migration that has not yet been recorded in
/// `_sqlx_migrations`.
///
/// # Errors
/// Returns [`StorageError::Migrate`] with the offending migration's
/// description when an apply fails.
pub async fn run(pool: &Pool) -> Result<(), StorageError> {
    MIGRATOR
        .run(pool.write())
        .await
        .map_err(|e| StorageError::Migrate(e.to_string()))?;
    tracing::info!("migrations applied");
    Ok(())
}

/// Data-integrity preflight: fail LOUDLY if any `api_keys` row is owned by a
/// non-admin `users` account.
///
/// API keys are admin-only. The identity-unification migrations
/// fold request users (role `user`) into `users`, and a `user`-owned key that
/// slipped through must halt startup rather than silently downgrade a
/// privilege boundary.
///
/// # Errors
/// Returns [`StorageError`] when any `api_keys` row's owner has a role other
/// than `admin`.
pub async fn preflight_api_keys_admin_only(pool: &Pool) -> Result<(), StorageError> {
    let offenders = sqlx::query!(
        r#"SELECT
               k.id     AS "key_id!: i64",
               k.prefix AS "prefix!",
               u.id     AS "owner_id!: i64",
               u.role   AS "role!"
           FROM api_keys k
           JOIN users u ON u.id = k.user_id
           WHERE u.role <> ?1
           ORDER BY k.id"#,
        Role::Admin.as_str(),
    )
    .fetch_all(pool.read())
    .await?;
    if offenders.is_empty() {
        return Ok(());
    }
    let detail = offenders
        .iter()
        .map(|row| {
            format!(
                "key #{} (prefix {}) owned by user #{} role={}",
                row.key_id, row.prefix, row.owner_id, row.role,
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(StorageError::Migrate(format!(
        "api keys are admin-only, but {} non-admin-owned key(s) remain: {detail}",
        offenders.len(),
    )))
}

#[cfg(test)]
mod test;
