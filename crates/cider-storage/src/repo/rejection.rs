//! What an operator's rejection of a deleted file bars.

use cider_core::FailureReason;
use jiff::Timestamp;
use sqlx::SqliteConnection;

use super::blocklist::{self, BlocklistKind, BlocklistRepo, NewBlocklistEntry};
use super::grab_history::GrabRecord;
use super::grab_refusal::{self, NewGrabRefusal};
use crate::error::StorageError;

/// The release a deleted file came from, barred for good at the operator's
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// Blocklisted for every title.
    Release(NewBlocklistEntry),
    /// Barred for one track, with no blocklist entry: its grab chose one file
    /// of another title's release.
    ForTrack {
        refusal: NewGrabRefusal,
        /// The track the deleted file backed.
        track_id: i64,
    },
}

impl Rejection {
    pub(super) async fn write(&self, conn: &mut SqliteConnection) -> Result<(), StorageError> {
        match self {
            Self::Release(entry) => {
                blocklist::insert_with(conn, entry, BlocklistKind::Permanent).await
            }
            Self::ForTrack { refusal, track_id } => {
                grab_refusal::insert_for_track(conn, refusal, *track_id)
                    .await
                    .map(|_recorded| ())
            }
        }
    }
}

impl BlocklistRepo<'_> {
    /// What rejecting, at `at`, the copy `grab` brought bars: the release for
    /// the track `track_id` the file backed when `grab` is an item grab, else
    /// the release for every title. Writes nothing.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn rejection_of(
        &self,
        grab: &GrabRecord,
        track_id: Option<i64>,
        at: Timestamp,
    ) -> Result<Rejection, StorageError> {
        let is_item_grab = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM grab_tracks WHERE grab_id = ?1) AS "covers!: bool""#,
            grab.id,
        )
        .fetch_one(self.pool.read())
        .await?;
        let reason = FailureReason::DeletedByOperator.to_string();
        Ok(match track_id.filter(|_track_id| is_item_grab) {
            Some(track_id) => Rejection::ForTrack {
                refusal: NewGrabRefusal {
                    release_id: grab.release_id.clone(),
                    title: grab.title.clone(),
                    target: grab.media_target,
                    indexer: grab.indexer.clone(),
                    reason,
                    refused_at: at.as_second(),
                },
                track_id,
            },
            None => Rejection::Release(NewBlocklistEntry {
                release_id: grab.release_id.clone(),
                title: Some(grab.title.clone()),
                target: grab.media_target,
                reason,
                indexer: grab.indexer.clone(),
                blocklisted_at: at.as_second(),
            }),
        })
    }
}
