//! Which release group an album stands for: the groups the operator deleted, a
//! merge took in or the artist's discography leaves out, and the albums that are
//! one work.

use std::collections::{BTreeMap, HashMap};

use cider_core::{Album, MbId};
use jiff::Timestamp;

use super::AlbumRepo;
use crate::error::StorageError;
use crate::repo::convert::{datetime_to_unix, str_to_mb};
use crate::repo::title_delete::LeftDownloads;

/// Two albums of one artist that are one work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OneWorkPair {
    pub lower: i64,
    pub higher: i64,
}

/// A merge of two albums of one artist: `removed` goes, `kept` stays in its
/// place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumMerge {
    pub kept: i64,
    pub removed: i64,
}

/// The album holding a MusicBrainz release group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldingAlbum {
    pub id: i64,
    pub artist_id: i64,
    pub monitored: bool,
}

impl AlbumRepo<'_> {
    /// Delete album `id` as the operator does: everything an album delete
    /// removes goes, and its release group, with every group merged into it, is
    /// recorded as removed by the operator, in one transaction. Answers what an
    /// album delete does.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn delete_by_operator(&self, id: i64) -> Result<LeftDownloads, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        sqlx::query(
            "INSERT INTO deleted_release_groups (artist_id, mb_id, by_operator)
             SELECT artist_id, mb_id, 1 FROM albums WHERE id = ?1 AND mb_id IS NOT NULL
             ON CONFLICT (artist_id, mb_id) DO UPDATE SET by_operator = 1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE deleted_release_groups SET by_operator = 1 WHERE merged_into = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let left = super::remove_with(&mut tx, id).await?;
        tx.commit().await?;
        Ok(left)
    }

    /// The release groups of `artist_id`'s deleted albums.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn deleted_release_groups(&self, artist_id: i64) -> Result<Vec<MbId>, StorageError> {
        sqlx::query_scalar!(
            "SELECT mb_id FROM deleted_release_groups WHERE artist_id = ?1 ORDER BY mb_id",
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(str_to_mb)
        .collect()
    }

    /// Mark each album of `artist_id` with a release group as left out of the
    /// artist's discography when `listed` lacks its group, and as listed
    /// otherwise; returns how many albums changed.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the groups cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_discography(
        &self,
        artist_id: i64,
        listed: &[MbId],
    ) -> Result<u64, StorageError> {
        let listed = serde_json::to_string(&listed.iter().map(MbId::as_str).collect::<Vec<_>>())?;
        let noted = sqlx::query!(
            "UPDATE albums
                SET left_out_of_discography = (mb_id NOT IN (SELECT value FROM json_each(?2)))
              WHERE artist_id = ?1
                AND mb_id IS NOT NULL
                AND left_out_of_discography
                    <> (mb_id NOT IN (SELECT value FROM json_each(?2)))",
            artist_id,
            listed,
        )
        .execute(self.pool.write())
        .await?;
        Ok(noted.rows_affected())
    }

    /// Date each album of `artist_id` whose release group `dates` names as
    /// `dates` has it; returns how many albums changed.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the dates cannot be encoded, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn note_release_dates(
        &self,
        artist_id: i64,
        dates: &BTreeMap<MbId, Timestamp>,
    ) -> Result<u64, StorageError> {
        let dates: BTreeMap<&str, i64> = dates
            .iter()
            .map(|(mb_id, date)| (mb_id.as_str(), datetime_to_unix(*date)))
            .collect();
        let dates = serde_json::to_string(&dates)?;
        let noted = sqlx::query!(
            "UPDATE albums
                SET released_at = dated.value
               FROM json_each(?2) AS dated
              WHERE albums.artist_id = ?1
                AND albums.mb_id = dated.key
                AND albums.released_at IS NOT dated.value",
            artist_id,
            dates,
        )
        .execute(self.pool.write())
        .await?;
        Ok(noted.rows_affected())
    }

    /// Whether the album of release group `release_group` under artist `artist`
    /// was removed from the library by the operator and is not stored again:
    /// the artist deleted, or the release group's album deleted under any artist.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn is_removed(
        &self,
        artist: &MbId,
        release_group: &MbId,
    ) -> Result<bool, StorageError> {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                        SELECT 1 FROM deleted_artists
                         WHERE mb_id = ?1
                           AND NOT EXISTS (SELECT 1 FROM artists WHERE mb_id = ?1))
                 OR EXISTS (
                        SELECT 1 FROM deleted_release_groups AS deleted
                         WHERE deleted.mb_id = ?2
                           AND deleted.by_operator = 1 AND deleted.merged_into IS NULL
                           AND NOT EXISTS (SELECT 1 FROM albums WHERE mb_id = ?2))",
        )
        .bind(artist.as_str())
        .bind(release_group.as_str())
        .fetch_one(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// The album holding release group `mb_id`: the one stored under it, else
    /// the album a merge kept in place of the album that held it.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the id cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn holding(&self, mb_id: &MbId) -> Result<Option<Album>, StorageError> {
        match self.holding_each(&[mb_id]).await?.remove(mb_id) {
            Some(holding) => self.by_id(holding.id).await,
            None => Ok(None),
        }
    }

    /// The album holding each release group in `mb_ids`: the one stored under
    /// it, else the album a merge kept in place of the album that held it. A
    /// release group the library lacks has no entry.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the ids cannot be encoded,
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn holding_each(
        &self,
        mb_ids: &[&MbId],
    ) -> Result<HashMap<MbId, HoldingAlbum>, StorageError> {
        let asked = super::mb_id_list(mb_ids)?;
        sqlx::query!(
            r#"SELECT CAST(asked.value AS TEXT) AS "mb_id!: String", albums.id AS "id!: i64",
                      albums.artist_id AS "artist_id!: i64",
                      albums.monitored AS "monitored!: bool"
               FROM json_each(?1) AS asked
               JOIN albums ON albums.id = COALESCE(
                    (SELECT id FROM albums WHERE mb_id = asked.value),
                    (SELECT merged_into FROM deleted_release_groups
                      WHERE mb_id = asked.value AND merged_into IS NOT NULL
                      ORDER BY artist_id LIMIT 1))"#,
            asked,
        )
        .fetch_all(self.pool.read())
        .await?
        .into_iter()
        .map(|row| {
            let holding = HoldingAlbum {
                id: row.id,
                artist_id: row.artist_id,
                monitored: row.monitored,
            };
            str_to_mb(row.mb_id).map(|mb_id| (mb_id, holding))
        })
        .collect()
    }

    /// The pairs of `artist_id`'s albums that are one work: each lists at least
    /// one track, every track carries a recording, and the two carry the same
    /// recordings one to one; in id order.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn one_work_pairs(&self, artist_id: i64) -> Result<Vec<OneWorkPair>, StorageError> {
        let pairs = sqlx::query!(
            r#"WITH works AS (
                   SELECT t.album_id AS album_id,
                          group_concat(t.mb_id, ' ' ORDER BY t.mb_id) AS recordings
                     FROM tracks t JOIN albums a ON a.id = t.album_id
                    WHERE a.artist_id = ?1
                    GROUP BY t.album_id
                   HAVING count(t.mb_id) = count(*)
               )
               SELECT one.album_id AS "lower!: i64", other.album_id AS "higher!: i64"
                 FROM works one
                 JOIN works other
                   ON other.recordings = one.recordings AND one.album_id < other.album_id
                ORDER BY one.album_id, other.album_id"#,
            artist_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(pairs
            .into_iter()
            .map(|pair| OneWorkPair {
                lower: pair.lower,
                higher: pair.higher,
            })
            .collect())
    }

    /// Carry out `merge` in one transaction: retire the removed album's open
    /// grabs, record its release group as merged into the album kept, monitor
    /// the album kept when the removed one was, delete the removed one. Answers
    /// the downloads left to remove; `None`, writing nothing, while the removed
    /// album holds a file or the two are not of one artist.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure; nothing is written then.
    pub async fn merge_into(
        &self,
        merge: AlbumMerge,
    ) -> Result<Option<LeftDownloads>, StorageError> {
        debug_assert_ne!(
            merge.removed, merge.kept,
            "precondition: an album is never merged into itself"
        );
        let mut tx = self.pool.begin_immediate().await?;
        let state = sqlx::query!(
            r#"SELECT removed.monitored AS "monitored!: bool",
                      EXISTS (SELECT 1 FROM track_files f JOIN tracks t ON t.id = f.track_id
                               WHERE t.album_id = removed.id) AS "holds_files!: bool"
                 FROM albums removed
                 JOIN albums kept
                   ON kept.id = ?2 AND kept.artist_id = removed.artist_id
                WHERE removed.id = ?1"#,
            merge.removed,
            merge.kept,
        )
        .fetch_optional(&mut *tx)
        .await?;
        let left = match state.filter(|state| !state.holds_files) {
            Some(state) => {
                if state.monitored {
                    super::set_monitored_with(&mut *tx, merge.kept, true).await?;
                }
                sqlx::query!(
                    "INSERT INTO deleted_release_groups (artist_id, mb_id, merged_into) \
                     SELECT artist_id, mb_id, ?2 FROM albums WHERE id = ?1 AND mb_id IS NOT NULL \
                     ON CONFLICT (artist_id, mb_id) \
                     DO UPDATE SET merged_into = excluded.merged_into",
                    merge.removed,
                    merge.kept,
                )
                .execute(&mut *tx)
                .await?;
                Some(super::remove_with(&mut tx, merge.removed).await?)
            }
            None => None,
        };
        tx.commit().await?;
        Ok(left)
    }
}
