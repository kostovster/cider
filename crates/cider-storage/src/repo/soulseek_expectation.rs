//! Server-owned match-time Soulseek expectations: the audio-file count and the
//! peer folders holding those files.
//!
//! A Soulseek album candidate is only safe to batch-grab against the audio-file
//! count the matcher recorded when it verified the folder. That expectation is
//! minted server-side at match time and echoed to the operator's picker, but a
//! grab is an authenticated caller supplying both the release's `download_url`
//! and the wire payload, so trusting a client-echoed count let the drift gate be
//! satisfied by the caller. This repo is the server-owned record of that count
//! and of the folders the grab lists, keyed by the release's stable
//! content-derived `release_id`: the grab path looks it up here instead of
//! reading the wire, and a missing row fails the count gate closed.
//!
//! Rows are pruned by age on each write — an expectation only has to outlive the
//! gap between a search surfacing a candidate and the operator (or the automatic
//! loop) grabbing it — so the table self-maintains without a background sweep.

use std::collections::BTreeSet;

use cider_core::SoulseekMatch;

use crate::error::StorageError;
use crate::pool::Pool;

// Generous: it only has to bridge the search→grab gap, but an operator may leave a release picker open a while, so a full week avoids failing a legitimate manual grab closed while still bounding the table.
const EXPECTATION_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Persistence for the `soulseek_match_expectations` table and its
/// `soulseek_match_folders`. Holds no secret.
pub struct SoulseekExpectationRepo<'a> {
    pool: &'a Pool,
}

impl<'a> SoulseekExpectationRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record (or refresh) the match-time expectation for `release_id`, its
    /// folders replacing any recorded before. Idempotent on the `release_id`
    /// primary key: a re-match overwrites the count, the folders and the
    /// timestamp. Then prunes rows past the retention window, so the table needs
    /// no background job.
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
        matched: &SoulseekMatch,
        matched_at: i64,
    ) -> Result<(), StorageError> {
        let count = i64::from(matched.audio_files());
        let mut tx = self.pool.begin_immediate().await?;
        // An update, never a replace: a replaced row would cascade away the
        // folders of a match the delete below has not yet read.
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
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"DELETE FROM soulseek_match_folders WHERE release_id = ?1"#,
            release_id,
        )
        .execute(&mut *tx)
        .await?;
        for folder in matched.folders() {
            sqlx::query!(
                r#"INSERT INTO soulseek_match_folders (release_id, folder) VALUES (?1, ?2)"#,
                release_id,
                folder,
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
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

    /// The persisted match-time expectation for `release_id`, or `None` when
    /// none was recorded with a folder — a never-matched release, a pruned row,
    /// or a torrent (which records nothing). The grab path's fail-closed gate
    /// treats `None` as "no expectation" and refuses the grab.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn get(&self, release_id: &str) -> Result<Option<SoulseekMatch>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT expectation.expected_audio_count AS "expected_audio_count!: u32",
                      folder.folder
               FROM soulseek_match_expectations AS expectation
               JOIN soulseek_match_folders AS folder ON folder.release_id = expectation.release_id
               WHERE expectation.release_id = ?1"#,
            release_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        let count = rows.first().map(|row| row.expected_audio_count);
        let folders: BTreeSet<String> = rows.into_iter().map(|row| row.folder).collect();
        Ok(count.and_then(|count| SoulseekMatch::of_folders(count, folders)))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use cider_core::SoulseekMatch;

    use crate::Storage;
    use crate::error::StorageError;
    use crate::test_util::{TestStorage, storage};

    fn matching(audio_files: u32, folders: &[&str]) -> SoulseekMatch {
        SoulseekMatch::of_folders(
            audio_files,
            folders.iter().map(|folder| (*folder).to_owned()).collect(),
        )
        .expect("a match names a folder")
    }

    async fn folder_rows(storage: &Storage) -> Vec<(String, String)> {
        sqlx::query_as("SELECT release_id, folder FROM soulseek_match_folders ORDER BY 1, 2")
            .fetch_all(storage.pool().read())
            .await
            .expect("the folder rows read")
    }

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
        sqlx::query("INSERT INTO soulseek_match_folders (release_id, folder) VALUES ('rid', 'A')")
            .execute(storage.pool().write())
            .await
            .expect("store its folder");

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
    async fn upsert_then_get_round_trips_the_count_and_the_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        assert_eq!(
            None,
            repo.get("rid").await.expect("get"),
            "an unrecorded release has no expectation",
        );
        let matched = matching(12, &[r"A\CD1", r"A\CD2"]);
        repo.upsert("rid", &matched, 1_000).await.expect("upsert");
        assert_eq!(Some(matched), repo.get("rid").await.expect("get"));
    }

    #[tokio::test]
    async fn a_rematch_replaces_the_count_and_the_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        repo.upsert("rid", &matching(8, &[r"A\CD1", r"A\CD2"]), 1_000)
            .await
            .expect("first");
        repo.upsert("rid", &matching(9, &["A"]), 2_000)
            .await
            .expect("second");
        assert_eq!(
            (
                Some(matching(9, &["A"])),
                vec![("rid".to_owned(), "A".to_owned())]
            ),
            (
                repo.get("rid").await.expect("get"),
                folder_rows(&storage).await
            ),
            "a re-match leaves only its own count and folders",
        );
    }

    #[tokio::test]
    async fn an_expectation_with_no_folder_reads_as_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO soulseek_match_expectations (release_id, expected_audio_count, matched_at)
             VALUES ('rid', 3, 1000)",
        )
        .execute(storage.pool().write())
        .await
        .expect("store a count recorded with no folder");

        assert_eq!(
            None,
            storage
                .soulseek_expectations()
                .get("rid")
                .await
                .expect("get"),
            "a count with no folder is no expectation, so the grab fails closed",
        );
    }

    #[tokio::test]
    async fn upsert_prunes_rows_past_the_retention_window_with_their_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        // An expectation matched long ago...
        repo.upsert("stale", &matching(3, &["Old"]), 0)
            .await
            .expect("stale");
        // ...is pruned once a fresh match advances the write clock past the TTL.
        let fresh_at = super::EXPECTATION_TTL_SECS + 1;
        repo.upsert("fresh", &matching(4, &["New"]), fresh_at)
            .await
            .expect("fresh");
        assert_eq!(
            (
                None,
                Some(matching(4, &["New"])),
                BTreeSet::from([("fresh".to_owned(), "New".to_owned())]),
            ),
            (
                repo.get("stale").await.expect("get stale"),
                repo.get("fresh").await.expect("get fresh"),
                folder_rows(&storage).await.into_iter().collect(),
            ),
            "a row older than the retention window is pruned on the next write, its folders \
             with it",
        );
    }
}
