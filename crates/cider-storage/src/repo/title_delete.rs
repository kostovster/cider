//! What a library title delete does to the grabs still open on the title.
//!
//! Grab rows are never deleted: file rows and `episode_history` rows reference
//! them.

use std::collections::BTreeSet;

use cider_core::{FailureReason, GrabStatus};
use sqlx::SqliteConnection;

use super::grab_target::{GrabTarget, TitleColumns};
use crate::error::StorageError;

/// The grab targets one title delete removes.
#[derive(Debug, Clone, Copy)]
pub enum DeletedTitle {
    /// One movie, series or album.
    One(GrabTarget),
    /// Every album of the artist with this id, which the artist delete
    /// cascades away.
    ArtistAlbums(i64),
}

pub(super) struct RetiredGrab {
    pub(super) id: i64,
    pub(super) download_client: i64,
    pub(super) external_id: Option<String>,
}

impl RetiredGrab {
    /// Its download, `None` for a grab whose client gave no handle.
    pub(super) fn into_download(self) -> Option<LeftDownload> {
        self.external_id.map(|external_id| LeftDownload {
            download_client: self.download_client,
            external_id,
        })
    }
}

/// A retired grab's download, still on its client.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeftDownload {
    /// The row id of the client that holds it.
    pub download_client: i64,
    /// The client's own handle for it.
    pub external_id: String,
}

/// The downloads retired grabs left on their clients, each once however many
/// grabs shared it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftDownloads(pub BTreeSet<LeftDownload>);

/// The open grabs a library delete retired. The delete cannot reach a download
/// client, so each grab's download stays there.
#[must_use = "remove or log the downloads left on their clients once the delete commits"]
pub struct RetiredOpenGrabs {
    grabs: Vec<RetiredGrab>,
    // The WARN line naming the delete and what the operator does.
    left_on_client: &'static str,
}

impl RetiredOpenGrabs {
    pub(super) const fn new(grabs: Vec<RetiredGrab>, left_on_client: &'static str) -> Self {
        Self {
            grabs,
            left_on_client,
        }
    }

    /// The download of each retired grab that has one.
    pub fn into_downloads(self) -> LeftDownloads {
        LeftDownloads(
            self.grabs
                .into_iter()
                .filter_map(RetiredGrab::into_download)
                .collect(),
        )
    }

    /// Log, at WARN, the download client and handle of each retired grab's
    /// download, which the operator has to remove from the client by hand.
    pub fn log_left_on_client(self) {
        let left_on_client = self.left_on_client;
        for grab in self.grabs {
            tracing::warn!(
                grab_id = grab.id,
                download_client = grab.download_client,
                external_id = ?grab.external_id,
                "{left_on_client}",
            );
        }
    }
}

const TITLE_DELETE_LEFT_ON_CLIENT: &str = "a library title delete retired its open grab; the \
                                           download stays on its client, remove it there by hand";

/// Retire every open grab of `deleted` as failed with
/// [`FailureReason::TitleDeleted`]. Runs on the caller's transaction, which must still
/// hold the title rows.
///
/// # Errors
/// Returns [`StorageError::Query`] on a query failure.
pub async fn retire_open(
    conn: &mut SqliteConnection,
    deleted: DeletedTitle,
) -> Result<RetiredOpenGrabs, StorageError> {
    let reason = FailureReason::TitleDeleted.to_string();
    let retired = match deleted {
        DeletedTitle::One(target) => {
            let title = TitleColumns::of(Some(target));
            sqlx::query_as!(
                RetiredGrab,
                r#"UPDATE grab_history SET status = ?4, failure_reason = ?5
                   WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3) AND status = ?6
                   RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
                title.movie,
                title.series,
                title.album,
                GrabStatus::Failed.as_str(),
                reason,
                GrabStatus::Grabbed.as_str(),
            )
            .fetch_all(&mut *conn)
            .await?
        }
        DeletedTitle::ArtistAlbums(artist_id) => {
            sqlx::query_as!(
                RetiredGrab,
                r#"UPDATE grab_history SET status = ?2, failure_reason = ?3
                   WHERE album_id IN (SELECT id FROM albums WHERE artist_id = ?1)
                     AND status = ?4
                   RETURNING id AS "id!", download_client AS "download_client!", external_id"#,
                artist_id,
                GrabStatus::Failed.as_str(),
                reason,
                GrabStatus::Grabbed.as_str(),
            )
            .fetch_all(&mut *conn)
            .await?
        }
    };
    Ok(RetiredOpenGrabs::new(retired, TITLE_DELETE_LEFT_ON_CLIENT))
}

#[cfg(test)]
mod test {
    use cider_core::{GrabStatus, GrabTargetKind};

    use crate::repo::blocklist::NewBlocklistEntry;
    use crate::repo::grab_history::{GrabbedBy, NewGrab};
    use crate::repo::grab_refusal::{NewGrabRefusal, Refusal};
    use crate::repo::grab_target::GrabTarget;
    use crate::test_util::{TestStorage, seed_title, storage};

    #[tokio::test]
    async fn a_raw_title_delete_leaves_no_grab_blocklist_or_refusal_row_naming_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        };
        seed_title(&storage, movie).await;
        let movie = Some(movie);
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: "rid-matrix".to_owned(),
                title: "The.Matrix.1999.1080p".to_owned(),
                indexer: None,
                download_client: 1,
                external_id: Some("hash-matrix".to_owned()),
                target: None,
                media_target: movie,
                by: GrabbedBy::Cider,
                status: GrabStatus::Imported,
                grabbed_at: 100,
            })
            .await
            .expect("the grab is recorded");
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: "rid-matrix-cam".to_owned(),
                title: Some("The.Matrix.1999.CAM".to_owned()),
                target: movie,
                reason: "unusable".to_owned(),
                indexer: None,
                blocklisted_at: 200,
            })
            .await
            .expect("the entry is recorded");
        let refusal = storage
            .grab_refusals()
            .record(&NewGrabRefusal {
                release_id: "rid-matrix-gone".to_owned(),
                title: "The.Matrix.1999.720p".to_owned(),
                target: movie,
                indexer: None,
                reason: "the release link answered 404".to_owned(),
                refused_at: 300,
            })
            .await
            .expect("the refusal is recorded");

        sqlx::query("DELETE FROM movies WHERE id = 7")
            .execute(storage.pool().write())
            .await
            .expect("the movie is deleted by hand");

        let grab_target = storage
            .grab_history()
            .by_id(grab.id)
            .await
            .expect("the grab reads")
            .expect("the grab is kept")
            .media_target;
        let entry_targets: Vec<Option<GrabTarget>> = storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .into_iter()
            .map(|entry| entry.target)
            .collect();
        let refused_movies = storage
            .grab_refusals()
            .newest_by_target(GrabTargetKind::Movie)
            .await
            .expect("the refusals read");
        assert_eq!(
            (Refusal::Recorded, None, vec![None], Vec::new()),
            (refusal, grab_target, entry_targets, refused_movies),
            "a title deleted outside the repos leaves no grab, blocklist entry or refusal \
             naming it, and every row is kept",
        );
    }
}
