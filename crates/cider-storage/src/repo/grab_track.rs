//! Item coverage: the tracks of its album an item grab covers, each with the
//! file the grab selected. A grab with a coverage row is an item grab, and
//! stays one when its track is deleted.

use std::collections::HashSet;

use cider_core::{FailureReason, GrabStatus};
use jiff::Timestamp;
use sqlx::{Executor, Sqlite, SqliteConnection};

use super::convert;
use super::grab_history::{self, GrabRecord, NewGrab};
use super::title_delete::RetiredGrab;
use crate::error::StorageError;
use crate::pool::Pool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewGrabTrack<'a> {
    pub grab_id: i64,
    pub track_id: i64,
    /// The file the grab selected for the track, relative to the download.
    pub file: &'a str,
}

/// A track an item grab covers, with the file the grab selected for it,
/// relative to the download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveredFile {
    pub track_id: i64,
    pub file: String,
}

/// One coverage row of an item grab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabTrack {
    /// The covered track; `None` once that track was deleted.
    pub track_id: Option<i64>,
    /// The file the grab selected for the track, relative to the download.
    pub file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Coverage {
    Recorded,
    /// Nothing was written: the track is not on the grab's album.
    OffAlbum,
}

pub struct GrabTrackRepo<'a> {
    pool: &'a Pool,
}

impl<'a> GrabTrackRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record that the grab covers the track with the file it selected, only
    /// while the track is on the album the grab names.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if the grab already covers the track, or
    /// [`StorageError::Query`] on any other query failure.
    pub async fn insert(&self, coverage: &NewGrabTrack<'_>) -> Result<Coverage, StorageError> {
        insert_with(self.pool.write(), coverage).await
    }

    /// Insert item grab `grab` and its coverage in one transaction, each
    /// covered track with the file the grab selected for it; `None`, writing
    /// nothing, when a track is not on the grab's album.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] if `covered` names a track twice, or
    /// [`StorageError::Query`] on any other query failure.
    pub async fn insert_item_grab(
        &self,
        grab: &NewGrab,
        covered: &[CoveredFile],
    ) -> Result<Option<GrabRecord>, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let record = grab_history::insert_with(&mut *tx, grab).await?;
        let mut coverage = Coverage::Recorded;
        for file in covered {
            if coverage == Coverage::Recorded {
                coverage = insert_with(
                    &mut *tx,
                    &NewGrabTrack {
                        grab_id: record.id,
                        track_id: file.track_id,
                        file: &file.file,
                    },
                )
                .await?;
            }
        }
        // An off-album row drops the transaction, writing nothing.
        match coverage {
            Coverage::Recorded => tx
                .commit()
                .await
                .map(|()| Some(record))
                .map_err(StorageError::from),
            Coverage::OffAlbum => Ok(None),
        }
    }

    /// The coverage of grab `grab_id`, in the order it was recorded; empty for
    /// a grab that is no item grab.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn for_grab(&self, grab_id: i64) -> Result<Vec<GrabTrack>, StorageError> {
        sqlx::query_as!(
            GrabTrack,
            r#"SELECT track_id AS "track_id?: i64", file
                 FROM grab_tracks WHERE grab_id = ?1 ORDER BY id"#,
            grab_id,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Which of `grab_ids` are item grabs.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_grabs_among(&self, grab_ids: &[i64]) -> Result<HashSet<i64>, StorageError> {
        let grab_ids = serde_json::to_string(grab_ids)?;
        sqlx::query_scalar!(
            "SELECT DISTINCT grab_id FROM grab_tracks
              WHERE grab_id IN (SELECT value FROM json_each(?1))",
            grab_ids,
        )
        .fetch_all(self.pool.read())
        .await
        .map(|grabs| grabs.into_iter().collect())
        .map_err(StorageError::from)
    }
}

async fn insert_with<'executor, E>(
    executor: E,
    coverage: &NewGrabTrack<'_>,
) -> Result<Coverage, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let written = sqlx::query!(
        "INSERT INTO grab_tracks (grab_id, track_id, file)
             SELECT g.id, t.id, ?3
               FROM grab_history g JOIN tracks t ON t.album_id = g.album_id
              WHERE g.id = ?1 AND t.id = ?2",
        coverage.grab_id,
        coverage.track_id,
        coverage.file,
    )
    .execute(executor)
    .await
    .map_err(|err| {
        convert::write_error(err, &format!("coverage of track {}", coverage.track_id))
    })?;
    Ok(if written.rows_affected() == 0 {
        Coverage::OffAlbum
    } else {
        Coverage::Recorded
    })
}

/// The open item grabs a track delete retired, their downloads still on their
/// clients.
#[must_use = "log the downloads left on their clients once the delete commits"]
pub struct RetiredItemGrabs(Vec<RetiredGrab>);

impl RetiredItemGrabs {
    /// Log, at WARN, the download client and handle of each retired grab's
    /// download.
    pub fn log_left_on_client(self) {
        for grab in self.0 {
            tracing::warn!(
                grab_id = grab.id,
                download_client = grab.download_client,
                external_id = ?grab.external_id,
                "a track delete retired the open grab of that track; its download leaves its client once it has finished, remove one that never finishes there by hand",
            );
        }
    }
}

// Runs on the caller's transaction after its track deletes: no blocklist entry
// and no history row, as a title delete's retirement.
pub(super) async fn retire_uncovered(
    conn: &mut SqliteConnection,
    at: Timestamp,
) -> Result<RetiredItemGrabs, StorageError> {
    let at = convert::datetime_to_unix(at);
    let reason = FailureReason::TrackDeleted.to_string();
    let retired = sqlx::query_as!(
        RetiredGrab,
        r#"UPDATE grab_history SET status = ?1, failure_reason = ?2, finished_at = ?3
            WHERE status = ?4
              AND EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = grab_history.id)
              AND NOT EXISTS (SELECT 1 FROM grab_tracks c
                               WHERE c.grab_id = grab_history.id AND c.track_id IS NOT NULL)
           RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
        GrabStatus::Failed.as_str(),
        reason,
        at,
        GrabStatus::Grabbed.as_str(),
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(RetiredItemGrabs(retired))
}
