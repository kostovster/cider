//! Download-blocklist persistence — releases the search must not grab again,
//! for good, for a while or until a newer music matcher runs, keyed on the
//! content-derived `release_id`. A row carries no secret.

use std::collections::HashSet;

use cider_core::{FailureReason, GrabStatus, GrabTargetKind};
use sqlx::{Executor, Sqlite};

use super::grab_history::GrabRecord;
use super::grab_target::{GrabTarget, TitleColumns};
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
mod test;
