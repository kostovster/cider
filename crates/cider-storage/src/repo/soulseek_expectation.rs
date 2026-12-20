//! Server-owned match-time Soulseek audio-file-count expectations.
//!
//! A Soulseek album candidate is only safe to batch-grab against the audio-file
//! count the matcher recorded when it verified the folder. That expectation is
//! minted server-side at match time and echoed to the operator's picker, but a
//! grab is an authenticated caller supplying both the release's `download_url`
//! and the wire payload, so trusting a client-echoed count let the drift gate be
//! satisfied by the caller. This repo is the server-owned record of that count,
//! keyed by the release's stable content-derived `release_id`: the grab path
//! looks it up here instead of reading the wire, and a missing row fails the
//! count gate closed.
//!
//! Rows are pruned by age on each write — an expectation only has to outlive the
//! gap between a search surfacing a candidate and the operator (or the automatic
//! loop) grabbing it — so the table self-maintains without a background sweep.

use crate::error::StorageError;
use crate::pool::Pool;

// Generous: it only has to bridge the search→grab gap, but an operator may leave a release picker open a while, so a full week avoids failing a legitimate manual grab closed while still bounding the table.
const EXPECTATION_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Persistence for the `soulseek_match_expectations` table. Holds no secret.
pub struct SoulseekExpectationRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SoulseekExpectationRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record (or refresh) the match-time expected audio-file count for
    /// `release_id`. Idempotent on the `release_id` primary key: a re-match
    /// overwrites the count and timestamp. Then prunes rows past the retention
    /// window, so the table needs no background job.
    ///
    /// The prune is **best-effort**: the expectation write above is the one the
    /// grab gate depends on, and pruning is pure housekeeping, so a transient
    /// prune failure is logged and swallowed rather than propagated. Wrapping both
    /// writes in a transaction would make the wanted expectation write roll back on
    /// a housekeeping failure and fail the whole search — the opposite of what is
    /// wanted; a lingering stale row is cleared by the next successful write.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the expectation write itself fails.
    pub async fn upsert(
        &self,
        release_id: &str,
        expected_audio_count: u32,
        matched_at: i64,
    ) -> Result<(), StorageError> {
        let count = i64::from(expected_audio_count);
        sqlx::query!(
            r#"INSERT INTO soulseek_match_expectations (release_id, expected_audio_count, matched_at)
               VALUES (?1, ?2, ?3)
               ON CONFLICT(release_id) DO UPDATE SET
                   expected_audio_count = excluded.expected_audio_count,
                   matched_at = excluded.matched_at"#,
            release_id,
            count,
            matched_at,
        )
        .execute(self.pool.write())
        .await?;
        let cutoff = matched_at - EXPECTATION_TTL_SECS;
        if let Err(err) = sqlx::query!(
            r#"DELETE FROM soulseek_match_expectations WHERE matched_at < ?1"#,
            cutoff,
        )
        .execute(self.pool.write())
        .await
        {
            tracing::warn!(
                error = %err,
                "pruning stale soulseek match expectations failed; stale rows retained until the next write"
            );
        }
        Ok(())
    }

    /// The persisted match-time expected audio-file count for `release_id`, or
    /// `None` when none was recorded — a never-matched release, a pruned row, or a
    /// torrent (which records nothing). The grab path's fail-closed count gate
    /// treats `None` as "no expectation" and refuses the grab.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self, release_id: &str) -> Result<Option<u32>, StorageError> {
        let row = sqlx::query!(
            r#"SELECT expected_audio_count AS "expected_audio_count!: u32"
               FROM soulseek_match_expectations
               WHERE release_id = ?1"#,
            release_id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        Ok(row.map(|row| row.expected_audio_count))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use crate::error::StorageError;
    use crate::test_util::{TestStorage, storage};

    #[tokio::test]
    async fn a_count_past_u32_is_a_decode_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO soulseek_match_expectations (release_id, expected_audio_count, matched_at)
             VALUES ('rid', 4294967296, 1000)",
        )
        .execute(storage.pool().write())
        .await
        .expect("store a count past u32");

        let read = storage.soulseek_expectations().get("rid").await;

        assert!(
            matches!(
                read,
                Err(StorageError::Query {
                    source: sqlx::Error::ColumnDecode { .. }
                })
            ),
            "the count past u32 read as {read:?}",
        );
    }

    #[tokio::test]
    async fn upsert_then_get_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        assert_eq!(
            None,
            repo.get("rid").await.expect("get"),
            "an unrecorded release has no expectation",
        );
        repo.upsert("rid", 12, 1_000).await.expect("upsert");
        assert_eq!(Some(12), repo.get("rid").await.expect("get"));
    }

    #[tokio::test]
    async fn upsert_overwrites_on_conflict() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        repo.upsert("rid", 8, 1_000).await.expect("first");
        repo.upsert("rid", 9, 2_000).await.expect("second");
        assert_eq!(
            Some(9),
            repo.get("rid").await.expect("get"),
            "a re-match overwrites the recorded count",
        );
    }

    #[tokio::test]
    async fn upsert_prunes_rows_past_the_retention_window() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        // An expectation matched long ago...
        repo.upsert("stale", 3, 0).await.expect("stale");
        // ...is pruned once a fresh match advances the write clock past the TTL.
        let fresh_at = super::EXPECTATION_TTL_SECS + 1;
        repo.upsert("fresh", 4, fresh_at).await.expect("fresh");
        assert_eq!(
            None,
            repo.get("stale").await.expect("get stale"),
            "a row older than the retention window is pruned on the next write",
        );
        assert_eq!(Some(4), repo.get("fresh").await.expect("get fresh"));
    }
}
