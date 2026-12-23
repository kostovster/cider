//! Download-blocklist persistence — releases the search must not grab again,
//! for good, for a while or until a newer music matcher runs, keyed on the
//! content-derived `release_id`. A row carries no secret.

use std::collections::HashSet;

use cider_core::{FailureReason, GrabStatus, GrabTargetKind};
use sqlx::{Executor, Sqlite};

use super::grab_history::{GrabRecord, GrabTarget, TitleColumns};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

/// How long a [`BlocklistKind::Temporary`] entry lasts after the release last
/// failed: 14 days, in seconds.
pub(crate) const TEMPORARY_BLOCKLIST_SECS: i64 = 14 * 24 * 60 * 60;

const PERMANENT: &str = "permanent";
const TEMPORARY: &str = "temporary";
const MATCHER: &str = "matcher";

// The statement that ends with this clause binds `TEMPORARY` at ?11 and
// `MATCHER` at ?12.
macro_rules! blocklist_upsert {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)*] r#"
               ON CONFLICT(release_id) DO UPDATE SET
                   title = COALESCE(excluded.title, download_blocklist.title),
                   movie_id = CASE WHEN COALESCE(excluded.movie_id, excluded.series_id,
                                                 excluded.album_id) IS NULL
                                   THEN download_blocklist.movie_id
                                   ELSE excluded.movie_id END,
                   series_id = CASE WHEN COALESCE(excluded.movie_id, excluded.series_id,
                                                  excluded.album_id) IS NULL
                                    THEN download_blocklist.series_id
                                    ELSE excluded.series_id END,
                   album_id = CASE WHEN COALESCE(excluded.movie_id, excluded.series_id,
                                                 excluded.album_id) IS NULL
                                   THEN download_blocklist.album_id
                                   ELSE excluded.album_id END,
                   indexer = COALESCE(excluded.indexer, download_blocklist.indexer),
                   blocklisted_at = excluded.blocklisted_at,
                   reason = CASE WHEN (CASE excluded.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                                   >= (CASE download_blocklist.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                                 THEN excluded.reason ELSE download_blocklist.reason END,
                   matcher_version = CASE WHEN (CASE excluded.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                                            >= (CASE download_blocklist.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                                          THEN excluded.matcher_version
                                          ELSE download_blocklist.matcher_version END,
                   kind = CASE WHEN (CASE excluded.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                                 >= (CASE download_blocklist.kind WHEN ?11 THEN 0 WHEN ?12 THEN 1 ELSE 2 END)
                               THEN excluded.kind ELSE download_blocklist.kind END"#
            $($rest)*)
    };
}

/// A version of the music import matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatcherVersion(i64);

impl MatcherVersion {
    #[must_use]
    pub const fn new(version: i64) -> Self {
        Self(version)
    }

    pub(crate) const fn version(self) -> i64 {
        self.0
    }
}

/// How long a blocklist entry bars its release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlocklistKind {
    /// Until the operator removes it.
    Permanent,
    /// For 14 days after the release last failed.
    Temporary,
    /// Until a music matcher newer than `version` runs.
    Matcher {
        /// The matcher that refused the release.
        version: MatcherVersion,
    },
}

struct KindColumns {
    kind: &'static str,
    matcher_version: Option<i64>,
}

impl BlocklistKind {
    const fn columns(self) -> KindColumns {
        match self {
            Self::Permanent => KindColumns {
                kind: PERMANENT,
                matcher_version: None,
            },
            Self::Temporary => KindColumns {
                kind: TEMPORARY,
                matcher_version: None,
            },
            Self::Matcher { version } => KindColumns {
                kind: MATCHER,
                matcher_version: Some(version.0),
            },
        }
    }

    // The pair is checked on read: SQLite cannot add a CHECK across two columns
    // to a table that already holds rows.
    fn from_columns(
        id: i64,
        kind: &str,
        matcher_version: Option<i64>,
    ) -> Result<Self, StorageError> {
        match (kind, matcher_version) {
            (PERMANENT, None) => Ok(Self::Permanent),
            (TEMPORARY, None) => Ok(Self::Temporary),
            (MATCHER, Some(version)) => Ok(Self::Matcher {
                version: MatcherVersion(version),
            }),
            _ => Err(StorageError::Query {
                source: sqlx::Error::Decode(
                    format!(
                        "download_blocklist row {id} has kind `{kind}` with matcher version {matcher_version:?}"
                    )
                    .into(),
                ),
            }),
        }
    }
}

/// A persisted blocklist entry.
///
/// Pure DTO — public fields per the *Encapsulate struct data* DTO exception.
/// No field is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistEntry {
    /// Surrogate primary key.
    pub id: i64,
    /// Stable content-derived release identifier — the blocklist key.
    pub release_id: String,
    /// Release title at blocklist time, or `None` when the caller supplied none.
    pub title: Option<String>,
    /// Typed library target the blocklisted release was grabbed for, or `None`
    /// for a release grabbed from the raw search surface.
    pub target: Option<GrabTarget>,
    /// Title of the movie, series or album [`Self::target`] names, read when
    /// the entry is listed, or `None` when there is no target or no row holds
    /// it.
    pub target_title: Option<String>,
    /// The artist of the album [`Self::target`] names, read with its title;
    /// `None` for every other target.
    pub target_artist: Option<String>,
    /// Why the release was blocklisted (e.g. the terminal download error).
    pub reason: String,
    /// The indexer the blocklisted grab came from, or `None` when the grab
    /// recorded none.
    pub indexer: Option<String>,
    /// Blocklist time, Unix seconds: when the release last failed.
    pub blocklisted_at: i64,
    /// How long the entry bars the release.
    pub kind: BlocklistKind,
}

impl BlocklistEntry {
    /// When a [`BlocklistKind::Temporary`] entry stops barring its release,
    /// Unix seconds; `None` for the kinds that last until something else
    /// lifts them.
    #[must_use]
    pub const fn expires_at(&self) -> Option<i64> {
        match self.kind {
            BlocklistKind::Temporary => {
                Some(self.blocklisted_at.strict_add(TEMPORARY_BLOCKLIST_SECS))
            }
            BlocklistKind::Permanent | BlocklistKind::Matcher { .. } => None,
        }
    }
}

/// Input to [`BlocklistRepo::insert`], which blocklists the release for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBlocklistEntry {
    /// Stable content-derived release identifier — the blocklist key.
    pub release_id: String,
    /// Release title at blocklist time, or `None`.
    pub title: Option<String>,
    /// Typed library target the release was grabbed for, or `None`.
    pub target: Option<GrabTarget>,
    /// Why the release was blocklisted.
    pub reason: String,
    /// The indexer the grab came from, when the grab recorded one.
    pub indexer: Option<String>,
    /// Blocklist time, Unix seconds.
    pub blocklisted_at: i64,
}

struct BlocklistRow {
    id: i64,
    release_id: String,
    title: Option<String>,
    movie_id: Option<i64>,
    series_id: Option<i64>,
    album_id: Option<i64>,
    target_title: Option<String>,
    target_artist: Option<String>,
    reason: String,
    indexer: Option<String>,
    blocklisted_at: i64,
    kind: String,
    matcher_version: Option<i64>,
}

impl BlocklistRow {
    // A temporary entry's expiry is derived on read, so its time must leave
    // room for the TTL.
    fn checked_kind(&self) -> Result<BlocklistKind, StorageError> {
        match BlocklistKind::from_columns(self.id, &self.kind, self.matcher_version)? {
            BlocklistKind::Temporary
                if self
                    .blocklisted_at
                    .checked_add(TEMPORARY_BLOCKLIST_SECS)
                    .is_none() =>
            {
                Err(StorageError::Query {
                    source: sqlx::Error::Decode(
                        format!(
                            "download_blocklist row {} has a blocklisted_at {} past any expiry",
                            self.id, self.blocklisted_at
                        )
                        .into(),
                    ),
                })
            }
            kind => Ok(kind),
        }
    }

    fn into_entry(self) -> Result<BlocklistEntry, StorageError> {
        let kind = self.checked_kind()?;
        let target = TitleColumns {
            movie: self.movie_id,
            series: self.series_id,
            album: self.album_id,
        }
        .target("download_blocklist", self.id)?;
        Ok(BlocklistEntry {
            id: self.id,
            release_id: self.release_id,
            title: self.title,
            target,
            target_title: self.target_title,
            target_artist: self.target_artist,
            reason: self.reason,
            indexer: self.indexer,
            blocklisted_at: self.blocklisted_at,
            kind,
        })
    }
}

/// The blocklisted `release_id` set as one search read it — the search path's
/// single full-set blocklist read.
///
/// Constructible **only** by [`BlocklistRepo::release_ids`]: the inner set is
/// private and this crate exposes no other constructor, so a stamping seam that
/// asks for a snapshot cannot be handed an empty stand-in and silently fail open
/// (every release would read "not blocklisted" and auto-grab). Query it with
/// [`Self::contains`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistSnapshot {
    release_ids: HashSet<String>,
    matcher: HashSet<String>,
}

impl BlocklistSnapshot {
    /// Whether `release_id` was blocklisted at the moment this snapshot was
    /// read. A later insert or removal is not reflected — the snapshot is a
    /// point-in-time verdict, not a live view.
    #[must_use]
    pub fn contains(&self, release_id: &str) -> bool {
        self.release_ids.contains(release_id)
    }

    /// Whether `release_id` was blocklisted as [`BlocklistKind::Permanent`] or
    /// [`BlocklistKind::Temporary`] at the moment this snapshot was read.
    #[must_use]
    pub fn bars_any_title(&self, release_id: &str) -> bool {
        self.contains(release_id) && !self.matcher.contains(release_id)
    }
}

/// Persistence for the `download_blocklist` table.
pub struct BlocklistRepo<'a> {
    pub(super) pool: &'a Pool,
}

impl<'a> BlocklistRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Blocklist a release for good ([`BlocklistKind::Permanent`]). A repeat
    /// blocklisting refreshes `blocklisted_at` (it reads as *last failed*),
    /// keeps the stored title, target and indexer where the new entry has
    /// none (a new target replaces the stored one whole), and keeps the stronger kind (permanent over matcher over
    /// temporary) with its reason and matcher version; an equal kind takes the
    /// new reason. `reason` is sanitised on the way in.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn insert(&self, entry: &NewBlocklistEntry) -> Result<(), StorageError> {
        insert_with(self.pool.write(), entry, BlocklistKind::Permanent).await
    }

    /// Blocklist the release of `grab` as `kind`, upserting as
    /// [`Self::insert`] does, labelled with the grab's title, target and
    /// indexer. Writes nothing and returns `false` when the grab's row no
    /// longer names the target `grab` was read with, or when it is an item
    /// grab (it covers tracks); the grab's status is not checked.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn insert_for_grab(
        &self,
        grab: &GrabRecord,
        reason: impl Into<FailureReason>,
        blocklisted_at: i64,
        kind: BlocklistKind,
    ) -> Result<bool, StorageError> {
        let title = TitleColumns::of(grab.media_target);
        let reason = redact::sanitize_failure_reason(&reason.into().to_string());
        let columns = kind.columns();
        // The new entry's title replaces the stored one whole, so the two never
        // mix into a row naming two titles.
        let written = super::with_sql!(sqlx::query {
            r#"INSERT INTO download_blocklist
                       (release_id, title, movie_id, series_id, album_id, reason, indexer,
                        blocklisted_at, kind, matcher_version)
                   SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
                    WHERE EXISTS (SELECT 1 FROM grab_history
                                   WHERE id = ?13 AND movie_id IS ?3 AND series_id IS ?4
                                     AND album_id IS ?5)
                      AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = ?13)"#
                + blocklist_upsert!(),
            grab.release_id,
            grab.title,
            title.movie,
            title.series,
            title.album,
            reason,
            grab.indexer,
            blocklisted_at,
            columns.kind,
            columns.matcher_version,
            TEMPORARY,
            MATCHER,
            grab.id,
        })
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    /// Every blocklisted `release_id`, as a [`BlocklistSnapshot`].
    ///
    /// This is the only way to obtain a [`BlocklistSnapshot`], so a seam that
    /// takes one has provably read the blocklist.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn release_ids(&self) -> Result<BlocklistSnapshot, StorageError> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT release_id, kind FROM download_blocklist")
                .fetch_all(self.pool.read())
                .await?;
        let matcher = rows
            .iter()
            .filter(|(_release_id, kind)| kind == MATCHER)
            .map(|(release_id, _kind)| release_id.clone())
            .collect();
        Ok(BlocklistSnapshot {
            release_ids: rows
                .into_iter()
                .map(|(release_id, _kind)| release_id)
                .collect(),
            matcher,
        })
    }

    /// List every blocklist entry, most recently blocklisted first then by id,
    /// each with the title of the library row its target names.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure or an undecodable kind, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn list(&self) -> Result<Vec<BlocklistEntry>, StorageError> {
        let rows = sqlx::query_as!(
            BlocklistRow,
            r#"SELECT
                   b.id AS "id!: i64",
                   b.release_id,
                   b.title AS "title?: String",
                   b.movie_id AS "movie_id?: i64",
                   b.series_id AS "series_id?: i64",
                   b.album_id AS "album_id?: i64",
                   COALESCE(m.title, s.title, a.title) AS "target_title?: String",
                   artist.name AS "target_artist?: String",
                   b.reason,
                   b.indexer AS "indexer?: String",
                   b.blocklisted_at AS "blocklisted_at!: i64",
                   b.kind,
                   b.matcher_version AS "matcher_version?: i64"
               FROM download_blocklist AS b
               LEFT JOIN movies AS m ON m.id = b.movie_id
               LEFT JOIN series AS s ON s.id = b.series_id
               LEFT JOIN albums AS a ON a.id = b.album_id
               LEFT JOIN artists AS artist ON artist.id = a.artist_id
               ORDER BY b.blocklisted_at DESC, b.id DESC"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(BlocklistRow::into_entry).collect()
    }

    /// Every blocklist entry recorded for the typed library target
    /// `(target_kind, target_id)`, most recently blocklisted first then by id,
    /// each with the title of the library row it names.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure or an undecodable kind, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn for_target(
        &self,
        target_kind: GrabTargetKind,
        target_id: i64,
    ) -> Result<Vec<BlocklistEntry>, StorageError> {
        let title = TitleColumns::of_title(target_kind, target_id);
        let rows = sqlx::query_as!(
            BlocklistRow,
            r#"SELECT
                   b.id AS "id!: i64",
                   b.release_id,
                   b.title AS "title?: String",
                   b.movie_id AS "movie_id?: i64",
                   b.series_id AS "series_id?: i64",
                   b.album_id AS "album_id?: i64",
                   COALESCE(m.title, s.title, a.title) AS "target_title?: String",
                   artist.name AS "target_artist?: String",
                   b.reason,
                   b.indexer AS "indexer?: String",
                   b.blocklisted_at AS "blocklisted_at!: i64",
                   b.kind,
                   b.matcher_version AS "matcher_version?: i64"
               FROM download_blocklist AS b
               LEFT JOIN movies AS m ON m.id = b.movie_id
               LEFT JOIN series AS s ON s.id = b.series_id
               LEFT JOIN albums AS a ON a.id = b.album_id
               LEFT JOIN artists AS artist ON artist.id = a.artist_id
               WHERE b.movie_id = ?1 OR b.series_id = ?2 OR b.album_id = ?3
               ORDER BY b.blocklisted_at DESC, b.id DESC"#,
            title.movie,
            title.series,
            title.album,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(BlocklistRow::into_entry).collect()
    }

    /// Remove `release_id` from the blocklist with its refusals and every
    /// album's matcher verdict on a failed grab of it (an imported grab's
    /// stays); `false`, touching nothing, when no entry was there.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure; nothing is removed
    /// then.
    pub async fn remove(&self, release_id: &str) -> Result<bool, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let removed = sqlx::query!(
            r#"DELETE FROM download_blocklist WHERE release_id = ?1"#,
            release_id,
        )
        .execute(&mut *tx)
        .await?
        .rows_affected()
            != 0;
        if removed {
            sqlx::query!(
                r#"DELETE FROM grab_refusal WHERE release_id = ?1"#,
                release_id,
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query!(
                r#"UPDATE grab_history SET matcher_version = NULL
                   WHERE release_id = ?1 AND status = ?2 AND matcher_version IS NOT NULL"#,
                release_id,
                GrabStatus::Failed.as_str(),
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Delete every entry that no longer bars its release at `now` (Unix
    /// seconds) and return them: a [`BlocklistKind::Temporary`] entry 14 days
    /// or more after its release last failed,
    /// and a [`BlocklistKind::Matcher`] entry a matcher older than `matcher`
    /// wrote. Permanent entries are never touched.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure or an undecodable kind, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn expire(
        &self,
        now: i64,
        matcher: MatcherVersion,
    ) -> Result<Vec<BlocklistEntry>, StorageError> {
        let last_expired_failure = now.strict_sub(TEMPORARY_BLOCKLIST_SECS);
        let rows = sqlx::query_as!(
            BlocklistRow,
            r#"DELETE FROM download_blocklist
               WHERE (kind = ?2 AND matcher_version < ?1)
                  OR (kind = ?3 AND blocklisted_at <= ?4)
               RETURNING
                   id AS "id!: i64",
                   release_id,
                   title AS "title?: String",
                   movie_id AS "movie_id?: i64",
                   series_id AS "series_id?: i64",
                   album_id AS "album_id?: i64",
                   COALESCE(
                       (SELECT m.title FROM movies AS m WHERE m.id = download_blocklist.movie_id),
                       (SELECT s.title FROM series AS s WHERE s.id = download_blocklist.series_id),
                       (SELECT a.title FROM albums AS a WHERE a.id = download_blocklist.album_id)
                   ) AS "target_title?: String",
                   (SELECT artist.name
                    FROM albums AS a JOIN artists AS artist ON artist.id = a.artist_id
                    WHERE a.id = download_blocklist.album_id) AS "target_artist?: String",
                   reason,
                   indexer AS "indexer?: String",
                   blocklisted_at AS "blocklisted_at!: i64",
                   kind,
                   matcher_version AS "matcher_version?: i64""#,
            matcher.0,
            MATCHER,
            TEMPORARY,
            last_expired_failure,
        )
        .fetch_all(self.pool.write())
        .await?;
        rows.into_iter().map(BlocklistRow::into_entry).collect()
    }
}

/// [`BlocklistRepo::insert`] as `kind` on a caller-supplied executor, with the
/// same upsert and the same `reason` sanitising.
///
/// # Errors
/// Returns [`StorageError::Query`] on a query failure.
pub(super) async fn insert_with<'executor, E>(
    executor: E,
    entry: &NewBlocklistEntry,
    kind: BlocklistKind,
) -> Result<(), StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let title = TitleColumns::of(entry.target);
    let reason = redact::sanitize_failure_reason(&entry.reason);
    let columns = kind.columns();
    super::with_sql!(sqlx::query {
        r#"INSERT INTO download_blocklist
                   (release_id, title, movie_id, series_id, album_id, reason, indexer,
                    blocklisted_at, kind, matcher_version)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"#
            + blocklist_upsert!(),
        entry.release_id,
        entry.title,
        title.movie,
        title.series,
        title.album,
        reason,
        entry.indexer,
        entry.blocklisted_at,
        columns.kind,
        columns.matcher_version,
        TEMPORARY,
        MATCHER,
    })
    .execute(executor)
    .await?;
    Ok(())
}

// The album's tracklist changed, so the matcher may judge the copies it refused
// for the album again: the verdicts on its failed grabs and its matcher entries
// go. An imported grab's verdict, the copies' refusals and every other entry
// stay.
pub(crate) async fn forget_refused_copies(
    conn: &mut sqlx::SqliteConnection,
    album_id: i64,
) -> Result<(), StorageError> {
    sqlx::query!(
        r#"UPDATE grab_history SET matcher_version = NULL
           WHERE album_id = ?1 AND status = ?2 AND matcher_version IS NOT NULL"#,
        album_id,
        GrabStatus::Failed.as_str(),
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        r#"DELETE FROM download_blocklist WHERE kind = ?1 AND album_id = ?2"#,
        MATCHER,
        album_id,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::HashSet;

    use cider_core::{GrabStatus, GrabTargetKind};

    use super::{GrabTarget, MatcherVersion, NewBlocklistEntry};
    use crate::repo::grab_history::NewGrab;
    use crate::repo::grab_refusal::{NewGrabRefusal, Refusal};
    use crate::storage::Storage;
    use crate::test_util::{self, TestStorage, seed_title, storage};

    fn sample(release_id: &str) -> NewBlocklistEntry {
        NewBlocklistEntry {
            release_id: release_id.to_owned(),
            title: Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
            target: None,
            reason: "stalled past the TTL".to_owned(),
            indexer: None,
            blocklisted_at: 100,
        }
    }

    #[tokio::test]
    async fn insert_then_release_ids_and_lists() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        assert!(
            !repo
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-1"),
            "absent release is not blocklisted",
        );
        repo.insert(&sample("rid-1")).await.expect("insert");
        assert!(
            repo.release_ids()
                .await
                .expect("release_ids")
                .contains("rid-1"),
            "inserted release is blocklisted",
        );
        let listed = repo.list().await.expect("list");
        assert_eq!(1, listed.len());
        assert_eq!("rid-1", listed[0].release_id);
        assert_eq!(
            Some("The.Matrix.1999.1080p.WEB-DL-FLUX"),
            listed[0].title.as_deref()
        );
    }

    #[tokio::test]
    async fn release_ids_returns_only_the_keys() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        assert!(
            repo.release_ids()
                .await
                .expect("release_ids")
                .release_ids
                .is_empty(),
            "an empty blocklist yields no keys",
        );
        repo.insert(&sample("rid-a")).await.expect("insert a");
        repo.insert(&sample("rid-b")).await.expect("insert b");
        assert_eq!(
            HashSet::from(["rid-a".to_owned(), "rid-b".to_owned()]),
            repo.release_ids().await.expect("release_ids").release_ids,
        );
    }

    #[tokio::test]
    async fn re_blocklisting_refreshes_the_reason_rather_than_freezing_it() {
        // A release that fails repeatedly used to keep whatever the FIRST
        // failure said, discarding a later, more informative one — exactly the
        // detail someone debugging a failing tracker is looking for.
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        repo.insert(&sample("rid-dup")).await.expect("first");

        let mut second = sample("rid-dup");
        second.reason = "download client reported an error: unregistered torrent".to_owned();
        second.indexer = Some("rutracker".to_owned());
        second.blocklisted_at = 999;
        repo.insert(&second).await.expect("second insert");

        let listed = repo.list().await.expect("list");
        assert_eq!(1, listed.len(), "the UNIQUE release_id is not duplicated");
        assert_eq!(
            "download client reported an error: unregistered torrent", listed[0].reason,
            "the newer, more informative reason wins"
        );
        assert_eq!(Some("rutracker".to_owned()), listed[0].indexer);
        assert_eq!(999, listed[0].blocklisted_at, "and its timestamp with it");
    }

    #[tokio::test]
    async fn remove_reports_whether_a_row_existed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        repo.insert(&sample("rid-rm")).await.expect("insert");
        assert!(
            repo.remove("rid-rm").await.expect("remove"),
            "removing a present release returns true",
        );
        assert!(
            !repo
                .release_ids()
                .await
                .expect("release_ids")
                .contains("rid-rm"),
            "the release is gone after removal",
        );
        assert!(
            !repo.remove("rid-rm").await.expect("remove"),
            "removing an absent release returns false",
        );
    }

    #[tokio::test]
    async fn removing_a_copy_refused_twice_forgets_its_refusals() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let refusals = storage.grab_refusals();
        let refusal = |refused_at| NewGrabRefusal {
            release_id: "rid-lift".to_owned(),
            title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
            target: None,
            indexer: None,
            reason: "the soulseek peer did not answer the folder listing".to_owned(),
            refused_at,
        };
        refusals.record(&refusal(100)).await.expect("first refusal");
        refusals
            .record(&refusal(200))
            .await
            .expect("second refusal");

        let lifted = storage.blocklist().remove("rid-lift").await.expect("lift");
        let refused_again = refusals.record(&refusal(300)).await.expect("third refusal");

        assert_eq!(
            (true, Refusal::Recorded, false),
            (
                lifted,
                refused_again,
                storage
                    .blocklist()
                    .release_ids()
                    .await
                    .expect("release_ids")
                    .contains("rid-lift"),
            ),
            "a lifted copy starts over: one more refusal does not blocklist it again",
        );
    }

    #[tokio::test]
    async fn removing_an_entry_lifts_every_albums_verdict_on_its_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        judged_grab(&storage, "rid-lifted", "h-lifted-7", 7).await;
        judged_grab(&storage, "rid-lifted", "h-lifted-8", 8).await;
        judged_grab(&storage, "rid-kept", "h-kept", 7).await;
        storage
            .blocklist()
            .insert(&sample("rid-lifted"))
            .await
            .expect("the entry");

        let lifted = storage
            .blocklist()
            .remove("rid-lifted")
            .await
            .expect("lift");

        assert_eq!(
            (true, vec!["rid-kept".to_owned()], Vec::<String>::new()),
            (
                lifted,
                judged_ids(&storage, 7).await,
                judged_ids(&storage, 8).await
            ),
            "no album holds a verdict on the lifted release; another release keeps its own",
        );
    }

    #[tokio::test]
    async fn removing_an_entry_keeps_an_albums_imported_verdict_on_its_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        judged_grab_with_status(&storage, "rid-taken", "h-taken-7", 7, GrabStatus::Imported).await;
        judged_grab(&storage, "rid-taken", "h-taken-8", 8).await;
        storage
            .blocklist()
            .insert(&sample("rid-taken"))
            .await
            .expect("the entry");

        let lifted = storage.blocklist().remove("rid-taken").await.expect("lift");

        assert_eq!(
            (true, vec!["rid-taken".to_owned()], Vec::<String>::new()),
            (
                lifted,
                judged_ids(&storage, 7).await,
                judged_ids(&storage, 8).await
            ),
            "album 7 imported from the copy and keeps its verdict; album 8's refusal is lifted",
        );
    }

    #[tokio::test]
    async fn removing_an_absent_entry_lifts_no_verdict() {
        let TestStorage { storage, dir: _dir } = storage().await;
        judged_grab(&storage, "rid-never-blocklisted", "h-judged", 7).await;

        let lifted = storage
            .blocklist()
            .remove("rid-never-blocklisted")
            .await
            .expect("lift");

        assert_eq!(
            (false, vec!["rid-never-blocklisted".to_owned()]),
            (lifted, judged_ids(&storage, 7).await),
            "nothing was removed, so the album's verdict stands",
        );
    }

    #[tokio::test]
    async fn typed_target_round_trips() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: 42,
            },
        )
        .await;
        let repo = storage.blocklist();
        let mut entry = sample("rid-target");
        entry.target = Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: 42,
        });
        repo.insert(&entry).await.expect("insert");
        let listed = repo.list().await.expect("list");
        assert_eq!(
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 42,
            }),
            listed[0].target,
        );
    }

    #[tokio::test]
    async fn list_orders_most_recent_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        let mut older = sample("old");
        older.blocklisted_at = 100;
        repo.insert(&older).await.expect("older");
        let mut newer = sample("new");
        newer.blocklisted_at = 200;
        repo.insert(&newer).await.expect("newer");
        let listed = repo.list().await.expect("list");
        assert_eq!(
            vec!["new".to_owned(), "old".to_owned()],
            listed
                .iter()
                .map(|e| e.release_id.clone())
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn for_target_lists_only_that_targets_entries_most_recent_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for (kind, id) in [
            (GrabTargetKind::Movie, 7),
            (GrabTargetKind::Movie, 8),
            (GrabTargetKind::Album, 7),
        ] {
            seed_title(&storage, GrabTarget { kind, id }).await;
        }
        let repo = storage.blocklist();
        let target = |kind, id| Some(GrabTarget { kind, id });
        for (release_id, kind, id, at) in [
            ("rid-old", GrabTargetKind::Movie, 7, 100),
            ("rid-new", GrabTargetKind::Movie, 7, 200),
            ("rid-other-id", GrabTargetKind::Movie, 8, 300),
            ("rid-other-kind", GrabTargetKind::Album, 7, 400),
        ] {
            let mut entry = sample(release_id);
            entry.target = target(kind, id);
            entry.blocklisted_at = at;
            repo.insert(&entry).await.expect("seed entry");
        }
        repo.insert(&sample("rid-untargeted"))
            .await
            .expect("untargeted entry");

        let found: Vec<String> = repo
            .for_target(GrabTargetKind::Movie, 7)
            .await
            .expect("for_target")
            .into_iter()
            .map(|entry| entry.release_id)
            .collect();
        assert_eq!(vec!["rid-new", "rid-old"], found);
        assert!(
            repo.for_target(GrabTargetKind::Series, 7)
                .await
                .expect("for_target")
                .is_empty(),
            "the target kind is part of the key",
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    struct TitleIds {
        movie: i64,
        series: i64,
        album: i64,
    }

    async fn seed_titles(storage: &Storage) -> TitleIds {
        let pool = storage.pool().write();
        let root: i64 = sqlx::query_scalar(
            "INSERT INTO root_folders (path, media_type, created_at)
             VALUES ('/data', 'movies', 1) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .expect("root folder");
        let movie: i64 = sqlx::query_scalar(
            "INSERT INTO movies
                 (tmdb_id, title, genres, monitored, root_folder_id, quality_profile_id, added_at)
             VALUES (693134, 'Dune: Part Two', '[]', 1, ?1, 1, 1) RETURNING id",
        )
        .bind(root)
        .fetch_one(pool)
        .await
        .expect("movie");
        let series: i64 = sqlx::query_scalar(
            "INSERT INTO series (tvdb_id, title, status, quality_profile_id, root_folder_id, added_at)
             VALUES (81189, 'Breaking Bad', 'ended', 2, ?1, 1) RETURNING id",
        )
        .bind(root)
        .fetch_one(pool)
        .await
        .expect("series");
        let artist: i64 = sqlx::query_scalar(
            "INSERT INTO artists
                 (name, sort_name, metadata_profile_id, quality_profile_id, root_folder_id, added_at)
             VALUES ('Radiohead', 'Radiohead', 1, 3, ?1, 1) RETURNING id",
        )
        .bind(root)
        .fetch_one(pool)
        .await
        .expect("artist");
        let album: i64 = sqlx::query_scalar(
            "INSERT INTO albums (artist_id, title, release_type, monitored)
             VALUES (?1, 'OK Computer', 'Album', 1) RETURNING id",
        )
        .bind(artist)
        .fetch_one(pool)
        .await
        .expect("album");
        TitleIds {
            movie,
            series,
            album,
        }
    }

    #[tokio::test]
    async fn a_re_upsert_keeps_the_album_and_never_names_two_titles() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let titles = seed_titles(&storage).await;
        let repo = &storage.blocklist();
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: titles.album,
        };
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: titles.movie,
        };
        let target_after = |target| async move {
            repo.insert(&NewBlocklistEntry {
                target,
                ..sample("rid-1")
            })
            .await
            .expect("the entry is upserted");
            repo.list().await.expect("the blocklist reads")[0].target
        };

        let named = [
            target_after(Some(album)).await,
            target_after(None).await,
            target_after(Some(movie)).await,
        ];

        assert_eq!(
            [Some(album), Some(album), Some(movie)],
            named,
            "a re-upsert naming no title keeps the stored album, and one naming a movie \
             replaces it whole",
        );
    }

    #[tokio::test]
    async fn list_names_each_target_by_its_library_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.blocklist();
        let ids = seed_titles(&storage).await;
        assert_eq!(
            TitleIds {
                movie: 1,
                series: 1,
                album: 1,
            },
            ids,
            "the three kinds share row id 1, so only the kind can pick the title",
        );
        let TitleIds {
            movie,
            series,
            album,
        } = ids;
        for (release_id, target) in [
            ("rid-movie", Some((GrabTargetKind::Movie, movie))),
            ("rid-series", Some((GrabTargetKind::Series, series))),
            ("rid-album", Some((GrabTargetKind::Album, album))),
            ("rid-untargeted", None),
        ] {
            let mut entry = sample(release_id);
            entry.target = target.map(|(kind, id)| GrabTarget { kind, id });
            repo.insert(&entry).await.expect("insert");
        }

        let mut titles = repo
            .list()
            .await
            .expect("list")
            .into_iter()
            .map(|entry| (entry.release_id, entry.target_title, entry.target_artist))
            .collect::<Vec<_>>();
        titles.sort();
        assert_eq!(
            vec![
                (
                    "rid-album".to_owned(),
                    Some("OK Computer".to_owned()),
                    Some("Radiohead".to_owned()),
                ),
                (
                    "rid-movie".to_owned(),
                    Some("Dune: Part Two".to_owned()),
                    None
                ),
                (
                    "rid-series".to_owned(),
                    Some("Breaking Bad".to_owned()),
                    None
                ),
                ("rid-untargeted".to_owned(), None, None),
            ],
            titles,
            "each target reads its own kind's title and an album its artist; a missing row or no \
             target has none",
        );
    }

    mod guarded {
        use cider_core::{GrabStatus, GrabTargetKind, MediaType, QualityTier};

        use super::sample;
        use crate::repo::blocklist::{
            BlocklistEntry, BlocklistKind, GrabTarget, MatcherVersion, NewBlocklistEntry,
            TEMPORARY_BLOCKLIST_SECS,
        };
        use crate::repo::grab_history::{GrabRecord, NewGrab};
        use crate::repo::movie::NewMovie;
        use crate::storage::Storage;
        use crate::test_util::{self, Placement, TestStorage, storage};

        async fn movie(storage: &Storage) -> GrabTarget {
            let placement = Placement::seed(
                storage,
                "/data/movies",
                test_util::quality_profile(
                    "Test",
                    MediaType::Movies,
                    &[QualityTier::WebDl1080p],
                    QualityTier::WebDl1080p,
                ),
            )
            .await;
            let created = storage
                .movies()
                .create(&NewMovie {
                    year: Some(1999),
                    ..test_util::new_movie(603, "The Matrix", placement)
                })
                .await
                .expect("movie");
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: created.id,
            }
        }

        fn without_row_id(
            entry: BlocklistEntry,
        ) -> (
            String,
            Option<String>,
            Option<GrabTarget>,
            String,
            Option<String>,
            i64,
        ) {
            (
                entry.release_id,
                entry.title,
                entry.target,
                entry.reason,
                entry.indexer,
                entry.blocklisted_at,
            )
        }

        async fn grab(
            storage: &Storage,
            release_id: &str,
            target: Option<GrabTarget>,
            indexer: Option<&str>,
            status: GrabStatus,
        ) -> GrabRecord {
            storage
                .grab_history()
                .insert(&NewGrab {
                    indexer: indexer.map(str::to_owned),
                    external_id: Some(format!("hash-{release_id}")),
                    media_target: target,
                    status,
                    ..test_util::new_grab(release_id, "The.Matrix.1999.1080p.WEB-DL-FLUX", 1)
                })
                .await
                .expect("grab")
        }

        #[tokio::test]
        async fn writes_only_while_the_grab_still_names_a_title_that_exists() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            let live = movie(&storage).await;
            let open = grab(&storage, "rid-live", Some(live), None, GrabStatus::Grabbed).await;
            let untargeted =
                grab(&storage, "rid-untargeted", None, None, GrabStatus::Grabbed).await;
            // Flipped by a retirement of another grab on its client handle.
            let flipped = grab(
                &storage,
                "rid-flipped",
                Some(live),
                None,
                GrabStatus::Failed,
            )
            .await;
            for written in [&open, &untargeted, &flipped] {
                assert!(
                    repo.insert_for_grab(
                        written,
                        "stalled past the TTL",
                        100,
                        BlocklistKind::Temporary
                    )
                    .await
                    .expect("insert"),
                    "{}: the release is blocklisted",
                    written.release_id,
                );
            }
            // Read naming a series of `live`'s id; the row names the movie.
            let other_title = GrabRecord {
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: live.id,
                }),
                ..grab(
                    &storage,
                    "rid-other-title",
                    Some(live),
                    None,
                    GrabStatus::Grabbed,
                )
                .await
            };
            // Read while typed to `live`; a delete of it has since detached the row.
            let detached = GrabRecord {
                media_target: Some(live),
                ..grab(&storage, "rid-detached", None, None, GrabStatus::Grabbed).await
            };
            for skipped in [other_title, detached] {
                assert!(
                    !repo
                        .insert_for_grab(
                            &skipped,
                            "stalled past the TTL",
                            100,
                            BlocklistKind::Temporary
                        )
                        .await
                        .expect("insert"),
                    "{}: nothing is blocklisted",
                    skipped.release_id,
                );
            }
            assert_eq!(
                vec![
                    (
                        "rid-flipped".to_owned(),
                        Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
                        Some(live),
                        "stalled past the TTL".to_owned(),
                        None,
                        100,
                    ),
                    (
                        "rid-untargeted".to_owned(),
                        Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
                        None,
                        "stalled past the TTL".to_owned(),
                        None,
                        100,
                    ),
                    (
                        "rid-live".to_owned(),
                        Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
                        Some(live),
                        "stalled past the TTL".to_owned(),
                        None,
                        100,
                    ),
                ],
                repo.list()
                    .await
                    .expect("list")
                    .into_iter()
                    .map(without_row_id)
                    .collect::<Vec<_>>(),
                "only the grabs still naming a live title, or none, were written",
            );
        }

        #[tokio::test]
        async fn only_an_older_matchers_verdict_expires() {
            const REFUSED: &str = "completed download matched no track of its album";
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            let live = movie(&storage).await;
            for (release_id, writes) in [
                ("rid-old", vec![(REFUSED, Some(1))]),
                ("rid-current", vec![(REFUSED, Some(2))]),
                ("rid-stalled", vec![("stalled past the TTL", None)]),
                (
                    "rid-restalled",
                    vec![(REFUSED, Some(1)), ("stalled past the TTL", None)],
                ),
                (
                    "rid-stalled-then-refused",
                    vec![("stalled past the TTL", None), (REFUSED, Some(1))],
                ),
            ] {
                let grabbed =
                    grab(&storage, release_id, Some(live), None, GrabStatus::Grabbed).await;
                for (reason, matcher_version) in writes {
                    let kind = matcher_version.map_or(BlocklistKind::Temporary, |version| {
                        BlocklistKind::Matcher {
                            version: MatcherVersion::new(version),
                        }
                    });
                    assert!(
                        repo.insert_for_grab(&grabbed, reason, 100, kind)
                            .await
                            .expect("insert"),
                        "{release_id}: blocklisted",
                    );
                }
            }
            let replain = grab(
                &storage,
                "rid-replain",
                Some(live),
                None,
                GrabStatus::Grabbed,
            )
            .await;
            repo.insert_for_grab(
                &replain,
                REFUSED,
                100,
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(1),
                },
            )
            .await
            .expect("insert");
            repo.insert(&sample("rid-replain"))
                .await
                .expect("plain insert");

            let expired: Vec<(String, Option<String>)> = repo
                .expire(100, MatcherVersion::new(2))
                .await
                .expect("expire")
                .into_iter()
                .map(|entry| (entry.release_id, entry.target_title))
                .collect();
            let kept = repo.release_ids().await.expect("release_ids");

            assert_eq!(
                (
                    vec![
                        ("rid-old".to_owned(), Some("The Matrix".to_owned())),
                        ("rid-restalled".to_owned(), Some("The Matrix".to_owned())),
                        (
                            "rid-stalled-then-refused".to_owned(),
                            Some("The Matrix".to_owned())
                        ),
                    ],
                    [false, true, true, false, false, true]
                ),
                (
                    expired,
                    [
                        "rid-old",
                        "rid-current",
                        "rid-stalled",
                        "rid-restalled",
                        "rid-stalled-then-refused",
                        "rid-replain"
                    ]
                    .map(|release_id| kept.contains(release_id)),
                ),
                "only the older matcher's verdicts are deleted, carrying their target's title, \
                 a temporary failure before or after one included; the current matcher's, a \
                 temporary entry and a permanent one a verdict preceded stay",
            );
        }

        #[tokio::test]
        async fn upserts_a_re_blocklisted_release_as_the_plain_insert_does() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            let live = movie(&storage).await;
            let mut first = sample("rid-plain");
            first.target = Some(live);
            repo.insert(&first).await.expect("plain insert");
            repo.insert(&NewBlocklistEntry {
                release_id: "rid-plain".to_owned(),
                title: None,
                target: None,
                reason: "download client reported an error: unregistered torrent".to_owned(),
                indexer: Some("rutracker".to_owned()),
                blocklisted_at: 999,
            })
            .await
            .expect("plain insert");
            let typed = grab(
                &storage,
                "rid-guarded",
                Some(live),
                None,
                GrabStatus::Grabbed,
            )
            .await;
            let untargeted = grab(
                &storage,
                "rid-guarded",
                None,
                Some("rutracker"),
                GrabStatus::Grabbed,
            )
            .await;
            assert!(
                repo.insert_for_grab(
                    &typed,
                    "stalled past the TTL",
                    100,
                    BlocklistKind::Temporary
                )
                .await
                .expect("guarded insert"),
                "the typed grab's release is written",
            );
            assert!(
                repo.insert_for_grab(
                    &untargeted,
                    "download client reported an error: unregistered torrent",
                    999,
                    BlocklistKind::Temporary,
                )
                .await
                .expect("guarded insert"),
                "the untargeted grab's re-blocklist is written",
            );
            let refreshed = |release_id: &str| {
                (
                    release_id.to_owned(),
                    Some("The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned()),
                    Some(live),
                    "download client reported an error: unregistered torrent".to_owned(),
                    Some("rutracker".to_owned()),
                    999,
                )
            };
            assert_eq!(
                vec![refreshed("rid-guarded"), refreshed("rid-plain")],
                repo.list()
                    .await
                    .expect("list")
                    .into_iter()
                    .map(without_row_id)
                    .collect::<Vec<_>>(),
                "one row per release; the newer reason, indexer and time win and absent fields keep the stored ones",
            );
        }

        #[tokio::test]
        async fn the_stronger_kind_wins_and_keeps_its_reason() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            let live = movie(&storage).await;
            let mut deleted = sample("rid-deleted-then-stalled");
            deleted.reason = "deleted by operator".to_owned();
            repo.insert(&deleted).await.expect("the operator's entry");
            let restalled = grab(
                &storage,
                "rid-deleted-then-stalled",
                Some(live),
                None,
                GrabStatus::Grabbed,
            )
            .await;
            repo.insert_for_grab(
                &restalled,
                "stalled past the TTL",
                300,
                BlocklistKind::Temporary,
            )
            .await
            .expect("a later stall");
            let stalled = grab(
                &storage,
                "rid-stalled-then-deleted",
                Some(live),
                None,
                GrabStatus::Grabbed,
            )
            .await;
            repo.insert_for_grab(
                &stalled,
                "stalled past the TTL",
                100,
                BlocklistKind::Temporary,
            )
            .await
            .expect("a stall");
            let mut deleted_later = sample("rid-stalled-then-deleted");
            deleted_later.reason = "deleted by operator".to_owned();
            deleted_later.blocklisted_at = 400;
            repo.insert(&deleted_later).await.expect("a later delete");

            let entries: Vec<(String, String, i64, BlocklistKind, Option<i64>)> = repo
                .list()
                .await
                .expect("list")
                .into_iter()
                .map(|entry| {
                    let expires_at = entry.expires_at();
                    (
                        entry.release_id,
                        entry.reason,
                        entry.blocklisted_at,
                        entry.kind,
                        expires_at,
                    )
                })
                .collect();

            assert_eq!(
                vec![
                    (
                        "rid-stalled-then-deleted".to_owned(),
                        "deleted by operator".to_owned(),
                        400,
                        BlocklistKind::Permanent,
                        None,
                    ),
                    (
                        "rid-deleted-then-stalled".to_owned(),
                        "deleted by operator".to_owned(),
                        300,
                        BlocklistKind::Permanent,
                        None,
                    ),
                ],
                entries,
                "a permanent entry stays permanent with its reason whichever came first, \
                 and the time follows the last failure",
            );
        }

        #[tokio::test]
        async fn a_temporary_entry_expires_fourteen_days_after_its_last_failure() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            let untargeted = grab(&storage, "rid-stalled", None, None, GrabStatus::Grabbed).await;
            repo.insert_for_grab(
                &untargeted,
                "stalled past the TTL",
                100,
                BlocklistKind::Temporary,
            )
            .await
            .expect("a stall");

            assert_eq!(
                vec![Some(100 + TEMPORARY_BLOCKLIST_SECS)],
                repo.list()
                    .await
                    .expect("list")
                    .iter()
                    .map(BlocklistEntry::expires_at)
                    .collect::<Vec<_>>(),
            );
        }

        #[tokio::test]
        async fn an_entry_whose_kind_and_matcher_version_disagree_is_refused_on_read() {
            let mut refused = Vec::new();
            for (kind, matcher_version) in [("matcher", None), ("temporary", Some(3))] {
                let TestStorage { storage, dir: _dir } = storage().await;
                sqlx::query(
                    "INSERT INTO download_blocklist (release_id, reason, blocklisted_at, kind, matcher_version)
                     VALUES ('rid-bad', 'a reason', 1, ?1, ?2)",
                )
                .bind(kind)
                .bind(matcher_version)
                .execute(storage.pool().write())
                .await
                .expect("seed the row");
                refused.push(storage.blocklist().list().await.is_err());
            }
            assert_eq!(
                vec![true, true],
                refused,
                "a matcher entry with no version and a version on another kind are refused",
            );
        }

        #[tokio::test]
        async fn a_temporary_entry_with_no_room_for_its_expiry_is_refused_on_read() {
            let mut refused = Vec::new();
            for blocklisted_at in [i64::MAX - TEMPORARY_BLOCKLIST_SECS, i64::MAX] {
                let TestStorage { storage, dir: _dir } = storage().await;
                sqlx::query(
                    "INSERT INTO download_blocklist (release_id, reason, blocklisted_at, kind)
                     VALUES ('rid-late', 'a reason', ?1, 'temporary')",
                )
                .bind(blocklisted_at)
                .execute(storage.pool().write())
                .await
                .expect("seed the row");
                refused.push(storage.blocklist().list().await.is_err());
            }
            assert_eq!(
                vec![false, true],
                refused,
                "an entry is read while its expiry fits, and refused once it cannot",
            );
        }

        #[tokio::test]
        async fn a_temporary_entry_is_deleted_once_fourteen_days_have_passed() {
            let TestStorage { storage, dir: _dir } = storage().await;
            let repo = storage.blocklist();
            for release_id in ["rid-stalled", "rid-stalled-later"] {
                let untargeted = grab(&storage, release_id, None, None, GrabStatus::Grabbed).await;
                let at = if release_id == "rid-stalled" {
                    100
                } else {
                    101
                };
                repo.insert_for_grab(
                    &untargeted,
                    "stalled past the TTL",
                    at,
                    BlocklistKind::Temporary,
                )
                .await
                .expect("a stall");
            }
            repo.insert(&sample("rid-deleted"))
                .await
                .expect("permanent");

            let expired: Vec<String> = repo
                .expire(100 + TEMPORARY_BLOCKLIST_SECS, MatcherVersion::new(1))
                .await
                .expect("expire")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect();
            let kept = repo.release_ids().await.expect("release_ids");

            assert_eq!(
                (vec!["rid-stalled".to_owned()], [false, true, true]),
                (
                    expired,
                    ["rid-stalled", "rid-stalled-later", "rid-deleted"]
                        .map(|release_id| kept.contains(release_id)),
                ),
                "the entry whose fourteen days have run out goes; a younger one and a \
                 permanent one stay",
            );
        }
    }

    async fn judged_grab(storage: &Storage, release_id: &str, external_id: &str, album_id: i64) {
        judged_grab_with_status(
            storage,
            release_id,
            external_id,
            album_id,
            GrabStatus::Failed,
        )
        .await;
    }

    async fn judged_grab_with_status(
        storage: &Storage,
        release_id: &str,
        external_id: &str,
        album_id: i64,
        status: GrabStatus,
    ) {
        seed_title(
            storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            },
        )
        .await;
        let grabs = storage.grab_history();
        grabs
            .insert(&NewGrab {
                external_id: Some(external_id.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                status,
                ..test_util::new_grab(release_id, &format!("{release_id} title"), 100)
            })
            .await
            .expect("the grab");
        grabs
            .stamp_matcher_version(1, external_id, album_id, MatcherVersion::new(6))
            .await
            .expect("the verdict");
    }

    async fn judged_ids(storage: &Storage, album_id: i64) -> Vec<String> {
        storage
            .grab_history()
            .judged_releases(album_id, MatcherVersion::new(6))
            .await
            .expect("judged releases")
            .into_iter()
            .map(|judged| judged.release_id)
            .collect()
    }
}
