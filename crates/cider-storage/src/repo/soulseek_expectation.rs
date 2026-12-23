//! Server-owned match-time Soulseek expectations: the audio-file count and the
//! peer folders holding those files, keyed by a release's `release_id`.

use std::collections::BTreeSet;

use cider_core::SoulseekMatch;
use sqlx::SqliteConnection;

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

    /// Record the match of each `release_id`, all of them or none, replacing the
    /// count, folders and timestamp an id had (an id given twice keeps its later
    /// match), then prune the rows past the retention window; a failed prune is
    /// logged, never returned. With no match, nothing is written or pruned.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when a match cannot be written.
    pub async fn record(
        &self,
        matches: &[(&str, &SoulseekMatch)],
        matched_at: i64,
    ) -> Result<(), StorageError> {
        if matches.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin_immediate().await?;
        for (release_id, matched) in matches {
            write(&mut tx, release_id, matched, matched_at).await?;
        }
        tx.commit().await?;
        // Housekeeping outside the write unit: a failed prune must not roll back
        // the expectations the grab reads, and the next write retries it.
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
    /// or a torrent (which records nothing).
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

async fn write(
    conn: &mut SqliteConnection,
    release_id: &str,
    matched: &SoulseekMatch,
    matched_at: i64,
) -> Result<(), StorageError> {
    let count = i64::from(matched.audio_files());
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
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        r#"DELETE FROM soulseek_match_folders WHERE release_id = ?1"#,
        release_id,
    )
    .execute(&mut *conn)
    .await?;
    for folder in matched.folders() {
        sqlx::query!(
            r#"INSERT INTO soulseek_match_folders (release_id, folder) VALUES (?1, ?2)"#,
            release_id,
            folder,
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use cider_core::SoulseekMatch;

    use crate::Storage;
    use crate::error::StorageError;
    use crate::pool::contention::hold_write_lock;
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
    async fn record_then_get_round_trips_the_count_and_the_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        assert_eq!(
            None,
            repo.get("rid").await.expect("get"),
            "an unrecorded release has no expectation",
        );
        let matched = matching(12, &[r"A\CD1", r"A\CD2"]);
        repo.record(&[("rid", &matched)], 1_000)
            .await
            .expect("record");
        assert_eq!(Some(matched), repo.get("rid").await.expect("get"));
    }

    #[tokio::test]
    async fn every_match_of_a_search_is_recorded_and_the_later_of_one_release_stays() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .soulseek_expectations()
            .record(
                &[
                    ("twice", &matching(8, &[r"A\CD1", r"A\CD2"])),
                    ("once", &matching(3, &["B"])),
                    ("twice", &matching(9, &["A"])),
                ],
                1_000,
            )
            .await
            .expect("record");

        let counts: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT release_id, expected_audio_count, matched_at
             FROM soulseek_match_expectations ORDER BY 1",
        )
        .fetch_all(storage.pool().read())
        .await
        .expect("the expectation rows read");
        assert_eq!(
            (
                vec![
                    ("once".to_owned(), 3, 1_000),
                    ("twice".to_owned(), 9, 1_000)
                ],
                vec![
                    ("once".to_owned(), "B".to_owned()),
                    ("twice".to_owned(), "A".to_owned())
                ],
            ),
            (counts, folder_rows(&storage).await),
            "each release has one row, a release given twice the count and folders of its later \
             match",
        );
    }

    #[tokio::test]
    async fn a_match_that_cannot_be_written_fails_the_search_and_keeps_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "CREATE TRIGGER refuse_second BEFORE INSERT ON soulseek_match_folders
             WHEN NEW.release_id = 'second'
             BEGIN SELECT RAISE(ABORT, 'write refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("refuse the second match");
        let repo = storage.soulseek_expectations();

        let recorded = repo
            .record(
                &[
                    ("first", &matching(3, &["A"])),
                    ("second", &matching(4, &["B"])),
                ],
                1_000,
            )
            .await;

        assert!(
            matches!(recorded, Err(StorageError::Query { .. })),
            "the refused write fails the call: {recorded:?}",
        );
        assert_eq!(
            None,
            repo.get("first").await.expect("get"),
            "the match written before the refused one is rolled back",
        );
    }

    #[tokio::test]
    async fn a_search_without_a_match_never_waits_for_the_writer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        hold_write_lock(storage.pool())
            .await
            .answer_without_the_writer(storage.soulseek_expectations().record(&[], 1_000))
            .await
            .expect("recording nothing succeeds");
    }

    #[tokio::test]
    async fn a_rematch_replaces_the_count_and_the_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        repo.record(&[("rid", &matching(8, &[r"A\CD1", r"A\CD2"]))], 1_000)
            .await
            .expect("first");
        repo.record(&[("rid", &matching(9, &["A"]))], 2_000)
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
    async fn record_prunes_rows_past_the_retention_window_with_their_folders() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        // An expectation matched long ago...
        repo.record(&[("stale", &matching(3, &["Old"]))], 0)
            .await
            .expect("stale");
        // ...is pruned once a fresh match advances the write clock past the TTL.
        let fresh_at = super::EXPECTATION_TTL_SECS + 1;
        repo.record(&[("fresh", &matching(4, &["New"]))], fresh_at)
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

    #[tokio::test]
    async fn a_failed_prune_keeps_the_new_expectation() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.soulseek_expectations();
        repo.record(&[("stale", &matching(3, &["Old"]))], 0)
            .await
            .expect("stale");
        sqlx::query(
            "CREATE TRIGGER refuse_prune BEFORE DELETE ON soulseek_match_expectations
             BEGIN SELECT RAISE(ABORT, 'prune refused'); END",
        )
        .execute(storage.pool().write())
        .await
        .expect("refuse every prune");

        let fresh_at = super::EXPECTATION_TTL_SECS + 1;
        repo.record(&[("fresh", &matching(4, &["New"]))], fresh_at)
            .await
            .expect("the expectation is recorded though the prune fails");

        assert_eq!(
            (Some(matching(3, &["Old"])), Some(matching(4, &["New"]))),
            (
                repo.get("stale").await.expect("get stale"),
                repo.get("fresh").await.expect("get fresh"),
            ),
            "a failed prune leaves both the stale and the fresh expectation",
        );
    }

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
}
