//! Raw read of the matcher verdict a `grab_history` row carries.

use cider_storage::Storage;

/// The matcher version stamped on grab `grab_id`, `None` when unjudged.
///
/// # Panics
/// Panics when the read fails or no such grab exists.
pub async fn matcher_version(storage: &Storage, grab_id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT matcher_version FROM grab_history WHERE id = ?1")
        .bind(grab_id)
        .fetch_one(storage.pool().read())
        .await
        .expect("the grab's matcher version reads")
}
