//! The music matcher's verdicts on grabs: which matcher judged a grab's
//! download, and the releases a search leaves ungrabbed for it.

use cider_core::GrabStatus;

use super::GrabHistoryRepo;
use crate::error::StorageError;
use crate::repo::blocklist::MatcherVersion;

/// A release a music matcher already judged for an album (returned by
/// [`GrabHistoryRepo::judged_releases`]): the identities a later candidate is
/// compared against.
///
/// Pure DTO — public fields per the *Encapsulate struct data* DTO exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgedRelease {
    /// The grab's content-derived release id — the blocklist's key.
    pub release_id: String,
    /// The grab's client-side handle, or `None` when the client reported none.
    /// A Soulseek handle names the peer and folder the batch came from.
    pub external_id: Option<String>,
    /// Whether the grab's files landed in the library.
    pub imported: bool,
}

impl<'a> GrabHistoryRepo<'a> {
    /// Record that music matcher `matcher_version` judged the download on
    /// `download_client`'s handle `external_id` for album `album_id`: every
    /// terminal grab of that album on that `(client, handle)` pair carries the
    /// version afterwards. A still-open grab is left unstamped. A grab of another
    /// album on the same download (a Soulseek folder or a torrent grabbed for
    /// two albums) is not: no matcher judged the download for that album.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn stamp_matcher_version(
        &self,
        download_client: i64,
        external_id: &str,
        album_id: i64,
        matcher_version: MatcherVersion,
    ) -> Result<(), StorageError> {
        let matcher_version = matcher_version.version();
        sqlx::query!(
            r#"UPDATE grab_history
               SET matcher_version = ?3
               WHERE download_client = ?1 AND external_id = ?2 AND status <> ?4
                 AND album_id = ?5"#,
            download_client,
            external_id,
            matcher_version,
            GrabStatus::Grabbed.as_str(),
            album_id,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Record matcher `matcher_version`'s verdict on grab `id` alone, once it
    /// is terminal; an open or absent grab is left as it is.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn stamp_matcher_version_of(
        &self,
        id: i64,
        matcher_version: MatcherVersion,
    ) -> Result<(), StorageError> {
        let matcher_version = matcher_version.version();
        sqlx::query!(
            r#"UPDATE grab_history SET matcher_version = ?2 WHERE id = ?1 AND status <> ?3"#,
            id,
            matcher_version,
            GrabStatus::Grabbed.as_str(),
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Every release album `album_id` holds a music matcher verdict on from
    /// matcher `matcher_version` or later so the search can leave it
    /// ungrabbed: the same matcher would reach the same verdict on the same
    /// files. A verdict of an older matcher, a grab no matcher judged, or an
    /// item grab is not returned.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn judged_releases(
        &self,
        album_id: i64,
        matcher_version: MatcherVersion,
    ) -> Result<Vec<JudgedRelease>, StorageError> {
        let matcher_version = matcher_version.version();
        let imported = GrabStatus::Imported.as_str();
        sqlx::query_as!(
            JudgedRelease,
            r#"SELECT release_id, external_id AS "external_id?: String",
                      status = ?3 AS "imported!: bool"
               FROM grab_history
               WHERE album_id = ?1 AND matcher_version >= ?2
                 AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = grab_history.id)
               ORDER BY id"#,
            album_id,
            matcher_version,
            imported,
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The release ids of the item grabs covering track `track_id` that a music
    /// matcher from `matcher_version` or later judged.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn judged_item_releases(
        &self,
        track_id: i64,
        matcher_version: MatcherVersion,
    ) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(
            "SELECT DISTINCT g.release_id
               FROM grab_tracks c JOIN grab_history g ON g.id = c.grab_id
              WHERE c.track_id = ?1 AND g.matcher_version >= ?2
              ORDER BY g.release_id",
        )
        .bind(track_id)
        .bind(matcher_version.version())
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }
}

#[cfg(test)]
mod test;
