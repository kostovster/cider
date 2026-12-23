//! Grab-refusal persistence — each time a download client or an indexer
//! refused one copy of a release at its grab, so the copy refused a second
//! time is blocklisted for a while.
//!
//! A refusal blocks nothing on its own. Refusals older than 14 days are
//! forgotten, so a copy whose temporary entry has expired starts again with
//! none.
//!
//! A copy an operator rejected for one track is kept here too; it is barred for
//! that track at once and for good.

use cider_core::{FailureReason, GrabTargetKind};
use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

use super::blocklist::{self, BlocklistKind, NewBlocklistEntry, TEMPORARY_BLOCKLIST_SECS};
use super::grab_history::{GrabTarget, TitleColumns};

const REFUSALS_TO_BLOCKLIST: i64 = 2;

/// One refusal of a copy at its grab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGrabRefusal {
    /// Stable content-derived identifier of the refused copy.
    pub release_id: String,
    /// The copy's release title.
    pub title: String,
    /// The library title the copy was grabbed for, or `None`.
    pub target: Option<GrabTarget>,
    /// The indexer the copy came from, when one is known.
    pub indexer: Option<String>,
    /// Why the copy was refused.
    pub reason: String,
    /// Refusal time, Unix seconds.
    pub refused_at: i64,
}

/// The newest refusal of a copy grabbed for one library title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabRefusal {
    /// The library title the copy was grabbed for.
    pub target: GrabTarget,
    /// Why the copy was refused.
    pub reason: String,
    /// Refusal time, Unix seconds.
    pub refused_at: i64,
}

/// What recording a refusal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The refusal was recorded; the copy is not blocklisted.
    Recorded,
    /// The refusal was recorded and blocklisted the copy as temporary.
    Blocklisted,
    /// Nothing was written: the library title the refusal names is gone.
    TargetGone,
}

struct GrabRefusalRow {
    id: i64,
    movie_id: Option<i64>,
    series_id: Option<i64>,
    album_id: Option<i64>,
    reason: String,
    refused_at: i64,
}

impl GrabRefusalRow {
    fn into_refusal(self) -> Result<GrabRefusal, StorageError> {
        let target = TitleColumns {
            movie: self.movie_id,
            series: self.series_id,
            album: self.album_id,
        }
        .target("grab_refusal", self.id)?
        .ok_or_else(|| {
            StorageError::MalformedData(format!("grab_refusal row {} names no title", self.id))
        })?;
        Ok(GrabRefusal {
            target,
            reason: self.reason,
            refused_at: self.refused_at,
        })
    }
}

// An operator's rejection speaks at once and for good: it is counted against no
// second one and never forgotten.
async fn forget_old(conn: &mut SqliteConnection, now: i64) -> Result<(), StorageError> {
    let forgotten_before = now.strict_sub(TEMPORARY_BLOCKLIST_SECS);
    let rejected = FailureReason::DeletedByOperator.to_string();
    sqlx::query!(
        "DELETE FROM grab_refusal WHERE refused_at <= ?1 AND reason <> ?2",
        forgotten_before,
        rejected,
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn insert_for_track(
    conn: &mut SqliteConnection,
    refusal: &NewGrabRefusal,
    track_id: i64,
) -> Result<Refusal, StorageError> {
    let title = TitleColumns::of(refusal.target);
    let recorded = sqlx::query(
        "INSERT INTO grab_refusal
             (release_id, movie_id, series_id, album_id, reason, refused_at, track_id)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
          WHERE EXISTS (SELECT 1 FROM tracks WHERE id = ?7)
            AND (?2 IS NULL OR EXISTS (SELECT 1 FROM movies WHERE id = ?2))
            AND (?3 IS NULL OR EXISTS (SELECT 1 FROM series WHERE id = ?3))
            AND (?4 IS NULL OR EXISTS (SELECT 1 FROM albums WHERE id = ?4))",
    )
    .bind(&refusal.release_id)
    .bind(title.movie)
    .bind(title.series)
    .bind(title.album)
    .bind(redact::sanitize_failure_reason(&refusal.reason))
    .bind(refusal.refused_at)
    .bind(track_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(if recorded == 0 {
        Refusal::TargetGone
    } else {
        Refusal::Recorded
    })
}

/// Persistence for the `grab_refusal` table.
pub struct GrabRefusalRepo<'a> {
    pool: &'a Pool,
}

impl<'a> GrabRefusalRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record `refusal`, forgetting refusals older than 14 days; the second
    /// refusal of one copy within that window blocklists it as [`BlocklistKind::Temporary`] (reason
    /// `grab refused twice: <reason>`). Writes nothing while the refusal names
    /// a title no row holds.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn record(&self, refusal: &NewGrabRefusal) -> Result<Refusal, StorageError> {
        let title = TitleColumns::of(refusal.target);
        let reason = redact::sanitize_failure_reason(&refusal.reason);
        let mut tx = self.pool.begin_immediate().await?;
        forget_old(&mut tx, refusal.refused_at).await?;
        // The insert and the check that its title exists are one statement, and
        // the write lock this transaction holds keeps a delete out until the
        // blocklist upsert below has run.
        let recorded = sqlx::query!(
            r#"INSERT INTO grab_refusal
                   (release_id, movie_id, series_id, album_id, reason, refused_at)
               SELECT ?1, ?2, ?3, ?4, ?5, ?6
                WHERE (?2 IS NULL OR EXISTS (SELECT 1 FROM movies WHERE id = ?2))
                  AND (?3 IS NULL OR EXISTS (SELECT 1 FROM series WHERE id = ?3))
                  AND (?4 IS NULL OR EXISTS (SELECT 1 FROM albums WHERE id = ?4))"#,
            refusal.release_id,
            title.movie,
            title.series,
            title.album,
            reason,
            refusal.refused_at,
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let outcome = if recorded == 0 {
            Refusal::TargetGone
        } else {
            // A refusal of an item grab's copy speaks for its track alone.
            let refusals: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM grab_refusal WHERE release_id = ?1 AND track_id IS NULL",
            )
            .bind(&refusal.release_id)
            .fetch_one(&mut *tx)
            .await?;
            if refusals >= REFUSALS_TO_BLOCKLIST {
                blocklist::insert_with(
                    &mut *tx,
                    &NewBlocklistEntry {
                        release_id: refusal.release_id.clone(),
                        title: Some(refusal.title.clone()),
                        target: refusal.target,
                        reason: FailureReason::RefusedTwice(reason).to_string(),
                        indexer: refusal.indexer.clone(),
                        blocklisted_at: refusal.refused_at,
                    },
                    BlocklistKind::Temporary,
                )
                .await?;
                Refusal::Blocklisted
            } else {
                Refusal::Recorded
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// Record `refusal` of a copy an item grab chose for track `track_id`,
    /// forgetting refusals older than 14 days; it never blocklists the copy.
    /// Writes nothing while the track or the title the refusal names is gone.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn record_for_track(
        &self,
        refusal: &NewGrabRefusal,
        track_id: i64,
    ) -> Result<Refusal, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        forget_old(&mut tx, refusal.refused_at).await?;
        let recorded = insert_for_track(&mut tx, refusal, track_id).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// The copies barred for track `track_id` alone, by release id: those an
    /// operator rejected for it, and those refused twice or more in the 14 days
    /// before `now` (Unix seconds).
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn barred_for_track(
        &self,
        track_id: i64,
        now: i64,
    ) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(
            "SELECT release_id FROM grab_refusal
              WHERE track_id = ?1
              GROUP BY release_id
             HAVING COUNT(*) FILTER (WHERE refused_at > ?2) >= ?3 OR MAX(reason = ?4)
              ORDER BY release_id",
        )
        .bind(track_id)
        .bind(now.strict_sub(TEMPORARY_BLOCKLIST_SECS))
        .bind(REFUSALS_TO_BLOCKLIST)
        .bind(FailureReason::DeletedByOperator.to_string())
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The newest refusal of each title of `kind` that has one, in title id
    /// order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn newest_by_target(
        &self,
        kind: GrabTargetKind,
    ) -> Result<Vec<GrabRefusal>, StorageError> {
        let movie = matches!(kind, GrabTargetKind::Movie);
        let series = matches!(kind, GrabTargetKind::Series);
        let album = matches!(kind, GrabTargetKind::Album);
        // SQLite takes the bare columns of the row MAX(refused_at) picks.
        let rows = sqlx::query_as!(
            GrabRefusalRow,
            r#"SELECT id AS "id!: i64",
                      movie_id AS "movie_id?: i64",
                      series_id AS "series_id?: i64",
                      album_id AS "album_id?: i64",
                      reason AS "reason!: String",
                      MAX(refused_at) AS "refused_at!: i64"
                 FROM grab_refusal
                WHERE (?1 AND movie_id IS NOT NULL)
                   OR (?2 AND series_id IS NOT NULL)
                   OR (?3 AND album_id IS NOT NULL)
                GROUP BY movie_id, series_id, album_id
                ORDER BY COALESCE(movie_id, series_id, album_id)"#,
            movie,
            series,
            album,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(GrabRefusalRow::into_refusal).collect()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::GrabTargetKind;

    use super::{GrabRefusal, NewGrabRefusal, Refusal, TEMPORARY_BLOCKLIST_SECS};
    use crate::pool::contention::run_against_a_held_write_lock;
    use crate::repo::blocklist::BlocklistKind;
    use crate::repo::grab_history::GrabTarget;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, seed_title, storage};

    fn refusal(release_id: &str, refused_at: i64) -> NewGrabRefusal {
        NewGrabRefusal {
            release_id: release_id.to_owned(),
            title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
            target: None,
            indexer: Some("primary".to_owned()),
            reason: "the soulseek peer did not answer the folder listing".to_owned(),
            refused_at,
        }
    }

    async fn blocklisted(storage: &Storage) -> Vec<(String, String, i64, BlocklistKind)> {
        storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .into_iter()
            .map(|entry| {
                (
                    entry.release_id,
                    entry.reason,
                    entry.blocklisted_at,
                    entry.kind,
                )
            })
            .collect()
    }

    async fn refusals_of(storage: &Storage, release_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM grab_refusal WHERE release_id = ?1")
            .bind(release_id)
            .fetch_one(storage.pool().read())
            .await
            .expect("the refusals read")
    }

    #[tokio::test]
    async fn the_second_refusal_of_a_copy_blocklists_it_for_a_while() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_refusals();

        let outcomes = [
            repo.record(&refusal("rid-a", 100)).await.expect("first"),
            repo.record(&refusal("rid-b", 150))
                .await
                .expect("other copy"),
            repo.record(&refusal("rid-a", 200)).await.expect("second"),
        ];

        assert_eq!(
            (
                [Refusal::Recorded, Refusal::Recorded, Refusal::Blocklisted],
                vec![(
                    "rid-a".to_owned(),
                    "grab refused twice: the soulseek peer did not answer the folder listing"
                        .to_owned(),
                    200,
                    BlocklistKind::Temporary,
                )],
            ),
            (outcomes, blocklisted(&storage).await),
            "only the copy refused twice is blocklisted, temporarily, at its second refusal",
        );
    }

    #[tokio::test]
    async fn a_refusal_older_than_the_window_is_forgotten() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_refusals();
        repo.record(&refusal("rid-a", 100)).await.expect("first");

        let second = repo
            .record(&refusal("rid-a", 100 + TEMPORARY_BLOCKLIST_SECS))
            .await
            .expect("second");

        assert_eq!(
            (Refusal::Recorded, Vec::new(), 1),
            (
                second,
                blocklisted(&storage).await,
                refusals_of(&storage, "rid-a").await,
            ),
            "a refusal fourteen days old no longer counts, and is gone",
        );
    }

    #[tokio::test]
    async fn a_refusal_naming_a_gone_title_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_refusals();
        let gone = NewGrabRefusal {
            target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: 41,
            }),
            ..refusal("rid-a", 100)
        };

        let outcome = repo.record(&gone).await.expect("record");

        assert_eq!(
            (Refusal::TargetGone, 0),
            (outcome, refusals_of(&storage, "rid-a").await),
            "a refusal for an album no row holds is not recorded",
        );
    }

    #[tokio::test]
    async fn recording_waits_for_another_writer() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_refusals();

        let outcome =
            run_against_a_held_write_lock(storage.pool(), repo.record(&refusal("rid-a", 100)))
                .await;

        assert_eq!(Refusal::Recorded, outcome);
    }

    #[tokio::test]
    async fn each_title_reads_its_newest_refusal() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for (kind, id) in [
            (GrabTargetKind::Album, 3),
            (GrabTargetKind::Album, 7),
            (GrabTargetKind::Movie, 7),
        ] {
            seed_title(&storage, GrabTarget { kind, id }).await;
        }
        sqlx::query(
            "INSERT INTO grab_refusal (release_id, movie_id, album_id, reason, refused_at)
             VALUES ('rid-a', NULL, 7, 'older', 100), ('rid-b', NULL, 7, 'newer', 300),
                    ('rid-c', NULL, 3, 'only', 200), ('rid-d', 7, NULL, 'a movie', 900),
                    ('rid-e', NULL, NULL, 'untargeted', 950)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the refusals are seeded");

        let album = |id, reason: &str, refused_at| GrabRefusal {
            target: GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            },
            reason: reason.to_owned(),
            refused_at,
        };
        assert_eq!(
            vec![album(3, "only", 200), album(7, "newer", 300)],
            storage
                .grab_refusals()
                .newest_by_target(GrabTargetKind::Album)
                .await
                .expect("the refusals read"),
            "each album gives its newest refusal; other kinds and untargeted ones are left out",
        );
    }
}
