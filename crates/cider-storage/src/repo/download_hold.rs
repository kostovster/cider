//! Persistence for `download_hold`: completed downloads held on their client,
//! each named by `(download_client, external_id)`.

use crate::error::StorageError;
use crate::pool::Pool;

/// A download held on its client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldDownload {
    /// The client-side handle id.
    pub external_id: String,
    /// The grab the download came from.
    pub grab_id: i64,
}

/// Persistence for the `download_hold` table. Holds no secret.
pub struct DownloadHoldRepo<'a> {
    pool: &'a Pool,
}

impl<'a> DownloadHoldRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Every download held on client `download_client`, oldest hold first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn for_client(
        &self,
        download_client: i64,
    ) -> Result<Vec<HeldDownload>, StorageError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT external_id, grab_id
             FROM download_hold
             WHERE download_client = ?1
             ORDER BY held_at, external_id",
        )
        .bind(download_client)
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(external_id, grab_id)| HeldDownload {
                external_id,
                grab_id,
            })
            .collect())
    }

    /// End the hold on download `external_id` of client `download_client`. A
    /// download not held is a quiet no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn release(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<(), StorageError> {
        sqlx::query("DELETE FROM download_hold WHERE download_client = ?1 AND external_id = ?2")
            .bind(download_client)
            .bind(external_id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::GrabStatus;

    use super::HeldDownload;
    use crate::repo::grab_history::{GrabbedBy, NewGrab};
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, hold_download, storage};

    async fn grab(storage: &Storage, client: i64, external_id: &str) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("rid-{external_id}"),
                title: "Pink Floyd - Animals".to_owned(),
                indexer: None,
                download_client: client,
                external_id: Some(external_id.to_owned()),
                target: None,
                media_target: None,
                by: GrabbedBy::Cider,
                status: GrabStatus::Failed,
                grabbed_at: 10,
            })
            .await
            .expect("grab")
            .id
    }

    fn held(external_id: &str, grab_id: i64) -> HeldDownload {
        HeldDownload {
            external_id: external_id.to_owned(),
            grab_id,
        }
    }

    #[tokio::test]
    async fn a_hold_is_listed_for_its_client_only_oldest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = grab(&storage, 1, "hash-a").await;
        let second = grab(&storage, 1, "hash-b").await;
        let other = grab(&storage, 2, "hash-a").await;
        hold_download(&storage, 1, "hash-b", second, 300).await;
        hold_download(&storage, 1, "hash-a", first, 200).await;
        hold_download(&storage, 2, "hash-a", other, 100).await;

        assert_eq!(
            vec![held("hash-a", first), held("hash-b", second)],
            storage
                .download_holds()
                .for_client(1)
                .await
                .expect("client 1 holds"),
            "client 1 lists its own holds, oldest first",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_released_hold_is_gone_and_releasing_an_unheld_download_is_a_no_op() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let grab_id = grab(&storage, 1, "hash-a").await;
        hold_download(&storage, 1, "hash-a", grab_id, 200).await;
        let repo = storage.download_holds();
        repo.release(1, "hash-a").await.expect("release");
        repo.release(1, "hash-never-held")
            .await
            .expect("release unheld");

        assert!(
            repo.for_client(1).await.expect("holds").is_empty(),
            "a released hold is no longer listed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn deleting_the_grab_drops_its_hold() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let grab_id = grab(&storage, 1, "hash-a").await;
        hold_download(&storage, 1, "hash-a", grab_id, 200).await;
        sqlx::query("DELETE FROM grab_history WHERE id = ?1")
            .bind(grab_id)
            .execute(storage.pool().write())
            .await
            .expect("delete grab");

        assert_eq!(
            Vec::<HeldDownload>::new(),
            storage.download_holds().for_client(1).await.expect("holds"),
            "a hold goes with its grab",
        );
        storage.close().await;
    }
}
