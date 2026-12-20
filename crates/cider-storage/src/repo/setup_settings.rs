//! First-run onboarding wizard completion.
//!
//! [`SetupSettingsRepo`] backs the singleton `setup_settings` row — the one-way
//! completion latch the first-run wizard writes on finish or
//! explicit dismiss. The per-prerequisite progress the wizard branches on is
//! computed live at the API layer from the tables it already queries and is not
//! stored here; the only persisted state is `completed_at`.
//!
//! The latch is strictly one-way: [`SetupSettingsRepo::mark_complete`] stamps `completed_at`
//! only when it is still NULL (first write wins) and nothing ever clears it, so
//! a later emptied library cannot resurrect the wizard.
//!
//! All timestamps are i64 Unix seconds supplied by the caller.

use sqlx::FromRow;

use crate::error::StorageError;
use crate::pool::Pool;

/// The persisted onboarding state — the singleton `setup_settings` row.
///
/// Pure DTO: public field per the DTO exception to *Encapsulate struct data*.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct SetupSettings {
    /// When the operator finished or dismissed the wizard, Unix seconds, or
    /// `None` while it has never been completed. Once set it is never cleared.
    pub completed_at: Option<i64>,
}

/// Persistence for the singleton `setup_settings` row. The row is seeded by the
/// migration, so [`Self::get`] always resolves.
#[derive(Debug)]
pub struct SetupSettingsRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SetupSettingsRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Read the current onboarding state. The singleton row is seeded by the
    /// migration, so this always returns a value.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self) -> Result<SetupSettings, StorageError> {
        sqlx::query_as::<_, SetupSettings>("SELECT completed_at FROM setup_settings WHERE id = 1")
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// Latch the wizard as complete at `completed_at`. One-way: `COALESCE`
    /// preserves an already-stamped time, so the first write wins and a later
    /// call is a no-op — the latch is never overwritten and never cleared.
    /// Returns the stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_complete(&self, completed_at: i64) -> Result<SetupSettings, StorageError> {
        sqlx::query_as::<_, SetupSettings>(
            "UPDATE setup_settings
             SET completed_at = COALESCE(completed_at, ?1)
             WHERE id = 1
             RETURNING completed_at",
        )
        .bind(completed_at)
        .fetch_one(self.pool.write())
        .await
        .map_err(StorageError::from)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::test_util::{TestStorage, storage};

    #[tokio::test]
    async fn fresh_row_has_no_completion() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let settings = storage.setup_settings().get().await.expect("get");
        assert_eq!(
            None, settings.completed_at,
            "fresh install: wizard not done"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn mark_complete_latches_once_and_is_one_way() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = storage
            .setup_settings()
            .mark_complete(1_700_000_000)
            .await
            .expect("first mark");
        assert_eq!(Some(1_700_000_000), first.completed_at);

        // A later mark never overwrites the latched time.
        let second = storage
            .setup_settings()
            .mark_complete(1_800_000_000)
            .await
            .expect("second mark");
        assert_eq!(
            Some(1_700_000_000),
            second.completed_at,
            "the first completion time is preserved",
        );

        // A fresh read agrees — the latch persisted and never reset.
        let reread = storage.setup_settings().get().await.expect("get");
        assert_eq!(Some(1_700_000_000), reread.completed_at);
        storage.close().await;
    }
}
