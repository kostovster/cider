//! Grab-history persistence — one row per release pushed to a download
//! client.
//!
//! A grab row carries no secret: the download URL is never stored, only the
//! stable content-derived `release_id` and the human-facing label fields
//! (title, source indexer, resolved category in `target`). The one field cider
//! does not author is `failure_reason` — the download client's own error text,
//! which on a private tracker routinely quotes the announce URL back — so it is
//! sanitised on the way in rather than trusted.

use std::collections::{HashMap, HashSet};

use cider_core::{
    EpisodeHistoryKind, FailureReason, GrabStatus, GrabTargetKind, RETRY_WINDOW, RetryAtOnce,
};
use jiff::Timestamp;
#[cfg(feature = "crypto")]
use sqlx::SqliteConnection;
use sqlx::{Executor, QueryBuilder, Row as _, Sqlite};

use super::blocklist::{MatcherVersion, TEMPORARY_BLOCKLIST_SECS};
use super::convert::{unix_to_datetime, unix_to_datetime_opt};
use super::failure_backoff::{ConsecutiveFailures, StoredStreak, TRACK_STREAK_END};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

// The item grabs `g` of track `?1` that speak against their copy: `?2` is the
// failed status, `?3` the reason of a download imported for another title,
// whose copy of the track nobody tried.
macro_rules! failed_item_grabs {
    () => {
        "grab_tracks c JOIN grab_history g ON g.id = c.grab_id
          WHERE c.track_id = ?1 AND g.status = ?2 AND g.finished_at IS NOT NULL
            AND g.failure_reason IS NOT ?3"
    };
}

const ITEM_FAILURES: &str = concat!(
    "WITH floor AS MATERIALIZED (
         SELECT MAX(created_at) AS at FROM track_history WHERE track_id = ?1 AND kind = ?4
     )
     SELECT COUNT(DISTINCT g.finished_at) AS streak, MAX(g.finished_at) AS streak_last
       FROM floor f JOIN ",
    failed_item_grabs!(),
    " AND (f.at IS NULL OR f.at < g.finished_at)"
);

const FAILED_ITEM_RELEASES: &str = concat!(
    "SELECT DISTINCT g.release_id FROM ",
    failed_item_grabs!(),
    " AND g.finished_at > ?4 ORDER BY g.release_id"
);

const TITLE_RETRIES: &str = "SELECT CASE
         WHEN EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = ?1) THEN NULL
         ELSE COUNT(*) END
       FROM grab_history
      WHERE (movie_id = ?2 OR album_id = ?3)
        AND retry_at_once = 1 AND status = ?4 AND finished_at > ?5";

const EPISODE_RETRIES: &str = "SELECT MAX(taken) FROM (
         SELECT COUNT(DISTINCT g.id) AS taken
           FROM episode_history covered
           LEFT JOIN episode_history h
             ON h.episode_id = covered.episode_id AND h.kind = ?2
           LEFT JOIN grab_history g
             ON g.id = h.grab_id
            AND g.retry_at_once = 1 AND g.status = ?3 AND g.finished_at > ?4
          WHERE covered.grab_id = ?1 AND covered.kind = ?2
          GROUP BY covered.episode_id)";

/// A movie, series or artist by row id: the titles the automatic search visits,
/// each holding the items it searches for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryScope {
    Movie(i64),
    Series(i64),
    Artist(i64),
}

/// The library entity a grab was recorded for: the typed link between a
/// download's `external_id` and the movie / series / album it lands into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabTarget {
    /// Which library entity kind the grab targets.
    pub kind: GrabTargetKind,
    /// The library row id of that entity.
    pub id: i64,
}

/// Who chose the release a grab took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabbedBy {
    /// cider's own search, or a caller naming no library title.
    Cider,
    /// The operator, from the release list of a library title.
    Operator {
        /// The episode whose list it was; `None` for any other list, and once
        /// that episode is gone.
        episode_id: Option<i64>,
    },
}

impl GrabbedBy {
    const fn is_operator(self) -> bool {
        matches!(self, Self::Operator { .. })
    }

    const fn episode_id(self) -> Option<i64> {
        match self {
            Self::Operator { episode_id } => episode_id,
            Self::Cider => None,
        }
    }
}

/// One open grab reduced to its library target and download handle.
/// Untargeted grabs (no `media_target`) are omitted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpenGrabTarget {
    /// Which library entity kind the open grab targets.
    pub kind: GrabTargetKind,
    /// The library row id of that entity.
    pub target_id: i64,
    /// Client-side handle id (qBittorrent info-hash) to intersect with the
    /// in-flight queue, or `None` when the client reported none (never
    /// downloading — it can match no queue item).
    pub external_id: Option<String>,
}

/// An open grab's download on an enabled client that reported its handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDownload {
    /// The grab's id; a grab recorded later has a higher one.
    pub grab_id: i64,
    pub download_client: i64,
    pub external_id: String,
}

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

/// A persisted grab record.
///
/// Pure DTO — public fields per the *Encapsulate struct data* DTO
/// exception. No field is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabRecord {
    /// Surrogate primary key.
    pub id: i64,
    /// Stable content-derived release identifier echoed from search.
    pub release_id: String,
    /// Release title at grab time.
    pub title: String,
    /// Source indexer label, or `None` when the caller supplied none.
    pub indexer: Option<String>,
    /// Download-client row id the release was pushed to.
    pub download_client: i64,
    /// Client-side handle id (qBittorrent info-hash), or `None` if the
    /// client did not report one.
    pub external_id: Option<String>,
    /// Free-form media-target hint, or `None`.
    pub target: Option<String>,
    /// Typed library target (movie / series / album row), or `None` for a grab
    /// from the raw search surface that has no library entity.
    pub media_target: Option<GrabTarget>,
    pub by: GrabbedBy,
    /// Grab lifecycle status. A grab starts `grabbed` (its download is in
    /// flight) and is flipped terminal by the import/reconcile loops:
    /// `imported` once its files land, or `failed` when the reconciler retires a
    /// download that never completed.
    pub status: GrabStatus,
    /// Grab time, Unix seconds.
    pub grabbed_at: i64,
    /// The last time cider saw this grab's downloaded bytes advance, Unix
    /// seconds, or `None` when it never has.
    pub last_progress_at: Option<i64>,
    /// The last time this grab was read waiting in its client (paused,
    /// queued, relocating) or its client was enabled again, Unix seconds, or
    /// `None` when neither happened.
    pub last_waiting_at: Option<i64>,
    /// Why the grab was retired, when it was — the download client's own error
    /// text where the client exposes one, otherwise the classification that
    /// fired. `None` on an open or imported grab. This is the forensic record:
    /// it is written for retirements that write no blocklist entry (a vanished
    /// download) and for the music leg, whose `track_history` rows carry no
    /// reason column.
    pub failure_reason: Option<String>,
}

impl GrabRecord {
    /// Whether the grab has left the open `grabbed` state — it was imported or
    /// retired as failed, and nothing further is owed on it.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    /// Whether the grab was retired as failed — its download never landed and
    /// [`Self::failure_reason`] says why, when that was recorded.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        matches!(self.status, GrabStatus::Failed)
    }
}

/// Input to [`GrabHistoryRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGrab {
    /// Stable content-derived release identifier echoed from search.
    pub release_id: String,
    /// Release title at grab time.
    pub title: String,
    /// Source indexer label, or `None`.
    pub indexer: Option<String>,
    /// Download-client row id the release was pushed to.
    pub download_client: i64,
    /// Client-side handle id, or `None`.
    pub external_id: Option<String>,
    /// Free-form media-target hint, or `None`.
    pub target: Option<String>,
    /// Typed library target (movie / series / album row), or `None`.
    pub media_target: Option<GrabTarget>,
    pub by: GrabbedBy,
    /// Initial grab lifecycle status — `grabbed` for a live grab (see
    /// [`GrabRecord::status`] for the terminal transitions).
    pub status: GrabStatus,
    /// Grab time, Unix seconds.
    pub grabbed_at: i64,
}

// Which retired handles a newest-grab read answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewestFailed {
    Any,
    Video,
}

struct GrabRow {
    id: i64,
    release_id: String,
    title: String,
    indexer: Option<String>,
    download_client: i64,
    external_id: Option<String>,
    target: Option<String>,
    movie_id: Option<i64>,
    series_id: Option<i64>,
    album_id: Option<i64>,
    picked_by_hand: bool,
    picked_episode_id: Option<i64>,
    status: String,
    grabbed_at: i64,
    last_progress_at: Option<i64>,
    last_waiting_at: Option<i64>,
    failure_reason: Option<String>,
}

impl GrabRow {
    fn into_record(self) -> Result<GrabRecord, StorageError> {
        let media_target = TitleColumns {
            movie: self.movie_id,
            series: self.series_id,
            album: self.album_id,
        }
        .target("grab_history", self.id)?;
        let status = GrabStatus::parse(&self.status).ok_or_else(|| {
            StorageError::MalformedData(format!(
                "grab_history row {} has unknown status {:?}",
                self.id, self.status
            ))
        })?;
        Ok(GrabRecord {
            id: self.id,
            release_id: self.release_id,
            title: self.title,
            indexer: self.indexer,
            download_client: self.download_client,
            external_id: self.external_id,
            target: self.target,
            media_target,
            by: if self.picked_by_hand {
                GrabbedBy::Operator {
                    episode_id: self.picked_episode_id,
                }
            } else {
                GrabbedBy::Cider
            },
            status,
            grabbed_at: self.grabbed_at,
            last_progress_at: self.last_progress_at,
            last_waiting_at: self.last_waiting_at,
            failure_reason: self.failure_reason,
        })
    }
}

// `GrabRow`'s typed column list, spliced into its queries by `with_sql!`.
macro_rules! grab_row {
    (@splice [$($callee:ident)::+] [$($done:tt)*] $($rest:tt)*) => {
        $crate::repo::with_sql!(@splice [$($callee)::+] [$($done)* r#"id AS "id!: i64",
                   release_id,
                   title,
                   indexer AS "indexer?: String",
                   download_client AS "download_client!: i64",
                   external_id AS "external_id?: String",
                   target AS "target?: String",
                   movie_id AS "movie_id?: i64",
                   series_id AS "series_id?: i64",
                   album_id AS "album_id?: i64",
                   picked_by_hand AS "picked_by_hand!: bool",
                   picked_episode_id AS "picked_episode_id?: i64",
                   status,
                   grabbed_at AS "grabbed_at!: i64",
                   last_progress_at AS "last_progress_at?: i64",
                   last_waiting_at AS "last_waiting_at?: i64",
                   failure_reason AS "failure_reason?: String""#
        ] $($rest)*)
    };
}

/// An open grab whose download has not moved for a while.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckGrab {
    /// The grab.
    pub grab_id: i64,
    /// The release title at grab time.
    pub title: String,
    /// The library title it was made for, if any.
    pub target: Option<GrabTarget>,
    /// The download client's name, or `None` once that client is gone.
    pub client: Option<String>,
    /// The download client's handle for the download, or `None` when the
    /// client returned none.
    pub external_id: Option<String>,
    /// Grab time, Unix seconds.
    pub grabbed_at: i64,
    /// When its bytes last moved, Unix seconds, or `None` when they never did.
    pub last_progress_at: Option<i64>,
}

/// Persistence for the `grab_history` table.
pub struct GrabHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> GrabHistoryRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a grab record and return the stored row.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn insert(&self, grab: &NewGrab) -> Result<GrabRecord, StorageError> {
        insert_with(self.pool.write(), grab).await
    }

    /// Fetch a grab record by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn by_id(&self, id: i64) -> Result<Option<GrabRecord>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history WHERE id = ?1"#,
            id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(GrabRow::into_record).transpose()
    }

    /// The most recent grab whose client-side handle is `external_id`, or
    /// `None` when none has it, so a re-grab onto the same handle resolves to
    /// its latest target.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn by_external_id(
        &self,
        external_id: &str,
    ) -> Result<Option<GrabRecord>, StorageError> {
        let row = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE external_id = ?1
               ORDER BY grabbed_at DESC, id DESC
               LIMIT 1"#,
            external_id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(GrabRow::into_record).transpose()
    }

    /// The grab that download client `download_client`'s handle `external_id`
    /// belongs to: the newest open one, the newest of all when none is open, or
    /// `None` when that client has none.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn by_client_handle(
        &self,
        download_client: i64,
        external_id: &str,
    ) -> Result<Option<GrabRecord>, StorageError> {
        let grabbed = GrabStatus::Grabbed.as_str();
        let row = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE download_client = ?1 AND external_id = ?2
               ORDER BY status = ?3 DESC, grabbed_at DESC, id DESC
               LIMIT 1"#,
            download_client,
            external_id,
            grabbed,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(GrabRow::into_record).transpose()
    }

    /// Resolve each of `external_ids` to the typed [`GrabTarget`] of its newest
    /// open grab, else of its newest one, keyed by the handle id. A handle with
    /// no grab row, or whose grabs name no title, is absent from the map. An
    /// empty slice returns an empty map without touching the database.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn media_targets_for(
        &self,
        external_ids: &[String],
    ) -> Result<HashMap<String, GrabTarget>, StorageError> {
        if external_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::new(
            "SELECT external_id, movie_id, series_id, album_id, id, grabbed_at \
             FROM grab_history WHERE external_id IN (",
        );
        let mut separated = builder.separated(", ");
        for id in external_ids {
            separated.push_bind(id);
        }
        builder.push(") ORDER BY status = ");
        builder.push_bind(GrabStatus::Grabbed.as_str());
        builder.push(" DESC, grabbed_at DESC, id DESC");
        let rows = builder.build().fetch_all(self.pool.read()).await?;
        let mut resolved: HashMap<String, GrabTarget> = HashMap::new();
        for row in rows {
            let external_id: String = row.try_get("external_id")?;
            if resolved.contains_key(&external_id) {
                continue;
            }
            let target = TitleColumns {
                movie: row.try_get("movie_id")?,
                series: row.try_get("series_id")?,
                album: row.try_get("album_id")?,
            }
            .target("grab_history", row.try_get("id")?)?;
            if let Some(target) = target {
                resolved.insert(external_id, target);
            }
        }
        Ok(resolved)
    }

    /// Record that the downloaded bytes of every open grab on download client
    /// `download_client`'s handle `external_id` advanced at Unix-seconds `at`.
    /// A handle with no open grab on that client is a no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn touch_progress(
        &self,
        download_client: i64,
        external_id: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        sqlx::query!(
            r#"UPDATE grab_history
               SET last_progress_at = ?3
               WHERE download_client = ?1 AND external_id = ?2 AND status = ?4"#,
            download_client,
            external_id,
            at,
            GrabStatus::Grabbed.as_str(),
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Record that every open grab on download client `download_client`'s
    /// handle `external_id` was read waiting in its client at Unix-seconds `at`.
    /// A handle with no open grab on that client is a no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn touch_waiting(
        &self,
        download_client: i64,
        external_id: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        sqlx::query!(
            r#"UPDATE grab_history
               SET last_waiting_at = ?3
               WHERE download_client = ?1 AND external_id = ?2 AND status = ?4"#,
            download_client,
            external_id,
            at,
            GrabStatus::Grabbed.as_str(),
        )
        .execute(self.pool.write())
        .await
        .map(|_done| ())
        .map_err(StorageError::from)
    }

    /// Take the one timed-out-file retry of the newest open grab on download
    /// client `download_client`'s handle `external_id`, stamping it at
    /// Unix-seconds `at`: `true` when this call took it, `false` when that grab
    /// already had its retry or none is open.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn take_timeout_retry(
        &self,
        download_client: i64,
        external_id: &str,
        at: i64,
    ) -> Result<bool, StorageError> {
        let grabbed = GrabStatus::Grabbed.as_str();
        sqlx::query!(
            r#"UPDATE grab_history
               SET timeout_retry_at = ?3
               WHERE id = (
                   SELECT id FROM grab_history
                   WHERE download_client = ?1 AND external_id = ?2 AND status = ?4
                   ORDER BY grabbed_at DESC, id DESC
                   LIMIT 1
               )
                 AND timeout_retry_at IS NULL"#,
            download_client,
            external_id,
            at,
            grabbed,
        )
        .execute(self.pool.write())
        .await
        .map(|done| done.rows_affected() == 1)
        .map_err(StorageError::from)
    }

    /// List every grab record, most recent first then by id.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn list(&self) -> Result<Vec<GrabRecord>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history ORDER BY grabbed_at DESC, id DESC"#,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(GrabRow::into_record).collect()
    }

    /// Set the lifecycle `status` of the grab row `id`, ended at `at` (Unix
    /// seconds). Updating an absent id matches nothing and is a quiet no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_status(
        &self,
        id: i64,
        status: GrabStatus,
        at: i64,
    ) -> Result<(), StorageError> {
        sqlx::query!(
            r#"UPDATE grab_history SET status = ?2, finished_at = ?3 WHERE id = ?1"#,
            id,
            status.as_str(),
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// End every open grab on download client `download_client`'s handle
    /// `external_id` at `at` (Unix seconds), whose download was imported for
    /// `title`: as `imported`, but one that names another title as `failed`,
    /// with that reason. With no `title` every one is `imported`; a pair with
    /// no open grab is a no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_imported_by_client_handle(
        &self,
        download_client: i64,
        external_id: &str,
        title: Option<GrabTarget>,
        at: i64,
    ) -> Result<(), StorageError> {
        // A client answers a second grab with the download it already lists, so
        // a handle can carry two open rows; ending only one strands the other.
        let imported_for = TitleColumns::of(title);
        let is_known = title.is_some();
        let imported_for_another = FailureReason::ImportedForAnother.to_string();
        sqlx::query!(
            r#"UPDATE grab_history
               SET finished_at = ?4,
                   (status, failure_reason) = (
                       SELECT CASE WHEN another THEN ?5 ELSE ?6 END,
                              CASE WHEN another THEN ?7 ELSE failure_reason END
                       FROM (SELECT ?8 AND ((movie_id IS NOT NULL AND movie_id IS NOT ?9)
                                         OR (series_id IS NOT NULL AND series_id IS NOT ?10)
                                         OR (album_id IS NOT NULL AND album_id IS NOT ?11)) AS another)
                   )
               WHERE download_client = ?1 AND external_id = ?2 AND status = ?3"#,
            download_client,
            external_id,
            GrabStatus::Grabbed.as_str(),
            at,
            GrabStatus::Failed.as_str(),
            GrabStatus::Imported.as_str(),
            imported_for_another,
            is_known,
            imported_for.movie,
            imported_for.series,
            imported_for.album,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Retire an open grab to `failed`, recording *why* on the row.
    ///
    /// Scoped to `status = 'grabbed'` so a terminal row is never rewritten and a
    /// repeated retirement cannot overwrite the first reason with a later
    /// re-walk's.
    ///
    /// Keyed by `(download_client, external_id)` rather than the handle alone
    /// because two same-kind clients can hold the same info-hash.
    /// Retiring an absent or already-terminal grab matches nothing and is a
    /// quiet no-op.
    ///
    /// `reason` may embed client-authored text, so it is stored through
    /// the redact module's sanitiser — query strings dropped, length capped.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn fail_by_client_handle(
        &self,
        download_client: i64,
        external_id: &str,
        reason: impl Into<FailureReason>,
        at: i64,
    ) -> Result<(), StorageError> {
        self.fail_handle(download_client, external_id, &reason.into(), at, false)
            .await
    }

    /// Retire the open grabs on download client `download_client`'s handle
    /// `external_id` to `failed`, ended at `at` (Unix seconds) with `reason`
    /// sanitised, and ask for the titles they covered to be searched again at
    /// once. A pair with no open grab is a quiet no-op.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn fail_asking_for_a_retry(
        &self,
        download_client: i64,
        external_id: &str,
        reason: impl Into<FailureReason>,
        at: i64,
    ) -> Result<(), StorageError> {
        self.fail_handle(download_client, external_id, &reason.into(), at, true)
            .await
    }

    async fn fail_handle(
        &self,
        download_client: i64,
        external_id: &str,
        reason: &FailureReason,
        at: i64,
        retry_at_once: bool,
    ) -> Result<(), StorageError> {
        let reason = redact::sanitize_failure_reason(&reason.to_string());
        sqlx::query!(
            r#"UPDATE grab_history
               SET status = ?3, failure_reason = ?4, finished_at = ?6, retry_at_once = ?7
               WHERE download_client = ?1 AND external_id = ?2 AND status = ?5"#,
            download_client,
            external_id,
            GrabStatus::Failed.as_str(),
            reason,
            GrabStatus::Grabbed.as_str(),
            at,
            retry_at_once,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// How many searches at once were asked for within [`RETRY_WINDOW`] of `now`
    /// for the title `grab` covers, the episode with the most for a series
    /// grab. `None` when it covers none: a grab made for no title, a series
    /// grab that recorded no episode, or an item grab.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure or on a count past
    /// `u32`.
    pub async fn retries_taken(
        &self,
        grab: &GrabRecord,
        now: Timestamp,
    ) -> Result<Option<u32>, StorageError> {
        let Some(target) = grab.media_target else {
            return Ok(None);
        };
        let failed = GrabStatus::Failed.as_str();
        let since = now.as_second().strict_sub(RETRY_WINDOW.as_secs());
        let taken: Option<i64> = match target.kind {
            GrabTargetKind::Series => sqlx::query_scalar(EPISODE_RETRIES)
                .bind(grab.id)
                .bind(EpisodeHistoryKind::Grabbed.as_str())
                .bind(failed)
                .bind(since),
            GrabTargetKind::Movie | GrabTargetKind::Album => {
                let title = TitleColumns::of(Some(target));
                sqlx::query_scalar(TITLE_RETRIES)
                    .bind(grab.id)
                    .bind(title.movie)
                    .bind(title.album)
                    .bind(failed)
                    .bind(since)
            }
        }
        .fetch_one(self.pool.read())
        .await?;
        taken
            .map(|taken| u32::try_from(taken).map_err(StorageError::decode))
            .transpose()
    }

    /// The items of `scope` owed a search at once as of `now`, by id: the
    /// movie itself, episodes of the series, or albums of the artist.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn retries_owed(
        &self,
        scope: RetryScope,
        now: Timestamp,
    ) -> Result<HashSet<i64>, StorageError> {
        let mut query = QueryBuilder::new(
            "SELECT item.id, item.last_search_at, MAX(g.finished_at) FROM grab_history g ",
        );
        match scope {
            RetryScope::Movie(id) => query
                .push("JOIN movies item ON item.id = g.movie_id WHERE g.movie_id = ")
                .push_bind(id),
            // `CROSS JOIN` keeps the few grabs outermost: no index leads from a
            // grab to its history rows.
            RetryScope::Series(id) => query
                .push("CROSS JOIN episode_history h ON h.grab_id = g.id AND h.kind = ")
                .push_bind(EpisodeHistoryKind::Grabbed.as_str())
                .push(" JOIN episodes item ON item.id = h.episode_id WHERE g.series_id = ")
                .push_bind(id),
            RetryScope::Artist(id) => query
                .push("JOIN albums item ON item.id = g.album_id WHERE item.artist_id = ")
                .push_bind(id),
        };
        query
            .push(" AND g.retry_at_once = 1 AND g.status = ")
            .push_bind(GrabStatus::Failed.as_str())
            .push(" GROUP BY item.id");
        let asked: Vec<(i64, Option<i64>, i64)> =
            query.build_query_as().fetch_all(self.pool.read()).await?;
        let mut owed = HashSet::new();
        for (item, last_search_at, asked_at) in asked {
            let retry = RetryAtOnce {
                asked_at: unix_to_datetime(asked_at, "grab_history.finished_at")?,
                last_search_at: unix_to_datetime_opt(last_search_at, "last_search_at")?,
            };
            if retry.is_owed(now) {
                owed.insert(item);
            }
        }
        Ok(owed)
    }

    /// Retire an open grab to `failed` by row id, recording why.
    ///
    /// The sibling of [`Self::fail_by_client_handle`] for a grab whose
    /// `external_id` is null — the download client never reported a handle.
    /// `reason` is sanitised exactly as that sibling's is.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn fail_by_id(
        &self,
        id: i64,
        reason: impl Into<FailureReason>,
        at: i64,
    ) -> Result<(), StorageError> {
        let reason = redact::sanitize_failure_reason(&reason.into().to_string());
        sqlx::query!(
            r#"UPDATE grab_history
               SET status = ?2, failure_reason = ?3, finished_at = ?5
               WHERE id = ?1 AND status = ?4"#,
            id,
            GrabStatus::Failed.as_str(),
            reason,
            GrabStatus::Grabbed.as_str(),
            at,
        )
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// Settle grab `id` as `imported` because the operator imported files of its
    /// download by hand: an open grab flips, and so does one an import loop
    /// retired `failed`, whose recorded failure reason is cleared with it (an
    /// imported grab records none). An imported grab, or an absent id, is a
    /// quiet no-op. The grab ends at `at` (Unix seconds); every other column,
    /// the matcher version included, is left as it is.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_imported_by_hand(&self, id: i64, at: i64) -> Result<(), StorageError> {
        sqlx::query(
            "UPDATE grab_history SET status = ?2, failure_reason = NULL, finished_at = ?5
             WHERE id = ?1 AND status IN (?3, ?4)",
        )
        .bind(id)
        .bind(GrabStatus::Imported.as_str())
        .bind(GrabStatus::Grabbed.as_str())
        .bind(GrabStatus::Failed.as_str())
        .bind(at)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    /// How many grabs imported, by the id of the indexer each was recorded on.
    /// A grab records the indexer whose name its label was when exactly one
    /// indexer carried that name.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn imported_by_indexer(&self) -> Result<HashMap<i64, u64>, StorageError> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT indexer_id, COUNT(*) FROM grab_history
              WHERE status = ?1 AND indexer_id IS NOT NULL
              GROUP BY indexer_id",
        )
        .bind(GrabStatus::Imported.as_str())
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(indexer_id, count)| {
                u64::try_from(count)
                    .map(|count| (indexer_id, count))
                    .map_err(StorageError::decode)
            })
            .collect()
    }

    /// The open grabs whose download has moved no bytes since before `before`
    /// (Unix seconds), counting from the grab when it never moved any, oldest
    /// grab first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn stuck(&self, before: i64) -> Result<Vec<StuckGrab>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT g.id AS "id!: i64", g.title, g.movie_id AS "movie_id?: i64",
                      g.series_id AS "series_id?: i64", g.album_id AS "album_id?: i64",
                      c.name AS "client?: String",
                      g.external_id AS "external_id?: String",
                      g.grabbed_at AS "grabbed_at!: i64",
                      g.last_progress_at AS "last_progress_at?: i64"
               FROM grab_history g
               LEFT JOIN download_clients c ON c.id = g.download_client
               WHERE g.status = ?1 AND COALESCE(g.last_progress_at, g.grabbed_at) < ?2
               ORDER BY g.grabbed_at, g.id"#,
            GrabStatus::Grabbed.as_str(),
            before,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(StuckGrab {
                    target: TitleColumns {
                        movie: row.movie_id,
                        series: row.series_id,
                        album: row.album_id,
                    }
                    .target("grab_history", row.id)?,
                    grab_id: row.id,
                    title: row.title,
                    client: row.client,
                    external_id: row.external_id,
                    grabbed_at: row.grabbed_at,
                    last_progress_at: row.last_progress_at,
                })
            })
            .collect()
    }

    /// Whether the library entity `(target_kind, target_id)` has an open grab —
    /// a row naming that title still in the `grabbed` status.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn has_open_grab(
        &self,
        target_kind: GrabTargetKind,
        target_id: i64,
    ) -> Result<bool, StorageError> {
        let title = TitleColumns::of_title(target_kind, target_id);
        let row = sqlx::query!(
            r#"SELECT EXISTS(
                   SELECT 1 FROM grab_history
                   WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3) AND status = ?4
               ) AS "present!: i64""#,
            title.movie,
            title.series,
            title.album,
            GrabStatus::Grabbed.as_str(),
        )
        .fetch_one(self.pool.read())
        .await?;
        Ok(row.present != 0)
    }

    /// Whether release `release_id` has an open grab naming `title`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn has_open_grab_of_release(
        &self,
        title: GrabTarget,
        release_id: &str,
    ) -> Result<bool, StorageError> {
        let columns = TitleColumns::of(Some(title));
        let row = sqlx::query!(
            r#"SELECT EXISTS(
                   SELECT 1 FROM grab_history
                   WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3)
                     AND release_id = ?4 AND status = ?5
               ) AS "present!: i64""#,
            columns.movie,
            columns.series,
            columns.album,
            release_id,
            GrabStatus::Grabbed.as_str(),
        )
        .fetch_one(self.pool.read())
        .await?;
        Ok(row.present != 0)
    }

    /// Every open grab — a row still in the `grabbed` status — most recent
    /// first then by id.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn open_grabs(&self) -> Result<Vec<GrabRecord>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE status = ?1
               ORDER BY grabbed_at DESC, id DESC"#,
            GrabStatus::Grabbed.as_str(),
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(GrabRow::into_record).collect()
    }

    /// The handles among `external_ids` on download client `download_client`
    /// whose grab cider already retired: the newest grab row on the
    /// `(download_client, external_id)` pair reads `failed`, and no other on it
    /// was imported since that one was made. An empty slice returns an empty set
    /// without touching the database.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn retired_handles(
        &self,
        download_client: i64,
        external_ids: &[&str],
    ) -> Result<HashSet<String>, StorageError> {
        self.newest_failed(download_client, external_ids, NewestFailed::Any)
            .await
    }

    /// The handles among `external_ids` on download client `download_client`
    /// whose newest grab on the pair reads `failed` and names a movie or a
    /// series, with no other on it imported since that one was made.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn retired_video_handles(
        &self,
        download_client: i64,
        external_ids: &[&str],
    ) -> Result<HashSet<String>, StorageError> {
        self.newest_failed(download_client, external_ids, NewestFailed::Video)
            .await
    }

    async fn newest_failed(
        &self,
        download_client: i64,
        external_ids: &[&str],
        naming: NewestFailed,
    ) -> Result<HashSet<String>, StorageError> {
        if external_ids.is_empty() {
            return Ok(HashSet::new());
        }
        // A variable-length `IN (…)` list cannot be a `query!` macro; every id is
        // still bound, never interpolated.
        let mut builder = QueryBuilder::new(
            "SELECT external_id, status, movie_id IS NOT NULL OR series_id IS NOT NULL AS video, \
                    status = ",
        );
        builder.push_bind(GrabStatus::Imported.as_str());
        builder.push(
            " AND finished_at >= MAX(grabbed_at) OVER (PARTITION BY external_id) AS imported_since \
             FROM grab_history WHERE download_client = ",
        );
        builder.push_bind(download_client);
        builder.push(" AND external_id IN (");
        let mut separated = builder.separated(", ");
        for id in external_ids {
            separated.push_bind(*id);
        }
        builder.push(") ORDER BY grabbed_at DESC, id DESC");
        let rows = builder.build().fetch_all(self.pool.read()).await?;
        let mut newest: HashMap<String, (String, bool)> = HashMap::new();
        let mut imported_since = HashSet::new();
        for row in rows {
            let external_id: String = row.try_get("external_id")?;
            if row
                .try_get::<Option<bool>, _>("imported_since")?
                .unwrap_or(false)
            {
                imported_since.insert(external_id.clone());
            }
            newest
                .entry(external_id)
                .or_insert((row.try_get("status")?, row.try_get("video")?));
        }
        Ok(newest
            .into_iter()
            .filter(|(external_id, (status, video))| {
                status == GrabStatus::Failed.as_str()
                    && (naming == NewestFailed::Any || *video)
                    && !imported_since.contains(external_id)
            })
            .map(|(external_id, _newest)| external_id)
            .collect())
    }

    /// Every grab recorded for the typed library target `(target_kind,
    /// target_id)`, in any status, most recent first then by id.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn for_target(
        &self,
        target_kind: GrabTargetKind,
        target_id: i64,
    ) -> Result<Vec<GrabRecord>, StorageError> {
        let title = TitleColumns::of_title(target_kind, target_id);
        let rows = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE movie_id = ?1 OR series_id = ?2 OR album_id = ?3
               ORDER BY grabbed_at DESC, id DESC"#,
            title.movie,
            title.series,
            title.album,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(GrabRow::into_record).collect()
    }

    /// Every grab a history row of episode `episode_id` links to — each release
    /// cider grabbed that covered the episode, a season pack included — in any
    /// status, most recent first then by id, each once.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn for_episode(&self, episode_id: i64) -> Result<Vec<GrabRecord>, StorageError> {
        let rows = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE id IN (
                   SELECT grab_id FROM episode_history
                   WHERE episode_id = ?1 AND grab_id IS NOT NULL
               )
               ORDER BY grabbed_at DESC, id DESC"#,
            episode_id,
        })
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(GrabRow::into_record).collect()
    }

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

    /// Whether album `album_id` has an open grab covering no single track: an
    /// album grab, not an item grab.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn has_open_album_grab(&self, album_id: i64) -> Result<bool, StorageError> {
        let present: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM grab_history g
                  WHERE g.album_id = ?1 AND g.status = ?2
                    AND NOT EXISTS (SELECT 1 FROM grab_tracks c WHERE c.grab_id = g.id))",
        )
        .bind(album_id)
        .bind(GrabStatus::Grabbed.as_str())
        .fetch_one(self.pool.read())
        .await?;
        Ok(present != 0)
    }

    /// Whether an open item grab covers track `track_id`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn has_open_item_grab(&self, track_id: i64) -> Result<bool, StorageError> {
        let present: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM grab_tracks c JOIN grab_history g ON g.id = c.grab_id
                  WHERE c.track_id = ?1 AND g.status = ?2)",
        )
        .bind(track_id)
        .bind(GrabStatus::Grabbed.as_str())
        .fetch_one(self.pool.read())
        .await?;
        Ok(present != 0)
    }

    /// Track `track_id`'s consecutive item-grab failures since it last
    /// imported a file: the distinct times an item grab covering it ended
    /// failed, and the newest of them. A grab ended with no end time counts
    /// none, nor does one whose download was imported for another title.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_failures(&self, track_id: i64) -> Result<ConsecutiveFailures, StorageError> {
        let streak = sqlx::query_as::<_, StoredStreak>(ITEM_FAILURES)
            .bind(track_id)
            .bind(GrabStatus::Failed.as_str())
            .bind(FailureReason::ImportedForAnother.to_string())
            .bind(TRACK_STREAK_END.as_str())
            .fetch_one(self.pool.read())
            .await?;
        ConsecutiveFailures::from_stored(streak.count, streak.last_failed_at)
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

    /// The release ids of the item grabs covering track `track_id` that ended
    /// failed in the 14 days before `now` (Unix seconds), but one whose download
    /// was imported for another title.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn failed_item_releases(
        &self,
        track_id: i64,
        now: i64,
    ) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(FAILED_ITEM_RELEASES)
            .bind(track_id)
            .bind(GrabStatus::Failed.as_str())
            .bind(FailureReason::ImportedForAnother.to_string())
            .bind(now.strict_sub(TEMPORARY_BLOCKLIST_SECS))
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The id of the newest grab, `0` before the first.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn newest_id(&self) -> Result<i64, StorageError> {
        sqlx::query_scalar!(r#"SELECT COALESCE(MAX(id), 0) AS "newest_id!: i64" FROM grab_history"#)
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The downloads of the open grabs on the enabled clients.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn open_downloads(&self) -> Result<Vec<OpenDownload>, StorageError> {
        sqlx::query_as!(
            OpenDownload,
            r#"SELECT g.id AS "grab_id!: i64", g.download_client AS "download_client!: i64",
                      g.external_id AS "external_id!: String"
               FROM grab_history g
               JOIN download_clients c ON c.id = g.download_client AND c.enabled
               WHERE g.status = ?1 AND g.external_id IS NOT NULL"#,
            GrabStatus::Grabbed.as_str(),
        )
        .fetch_all(self.pool.read())
        .await
        .map_err(StorageError::from)
    }

    /// Every open (`grabbed`) grab that carries a typed library target, projected
    /// to a `(kind, target_id, external_id)` [`OpenGrabTarget`]. Untargeted grabs
    /// (no `media_target`) are omitted; a terminal (`imported` / `failed`) grab is
    /// not returned.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title.
    pub async fn open_grab_targets(&self) -> Result<Vec<OpenGrabTarget>, StorageError> {
        let rows = sqlx::query!(
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id?: i64",
                   series_id AS "series_id?: i64",
                   album_id AS "album_id?: i64",
                   external_id AS "external_id?: String"
               FROM grab_history
               WHERE status = ?1"#,
            GrabStatus::Grabbed.as_str(),
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .filter_map(|row| {
                TitleColumns {
                    movie: row.movie_id,
                    series: row.series_id,
                    album: row.album_id,
                }
                .target("grab_history", row.id)
                .map(|target| {
                    target.map(|target| OpenGrabTarget {
                        kind: target.kind,
                        target_id: target.id,
                        external_id: row.external_id,
                    })
                })
                .transpose()
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TitleColumns {
    pub movie: Option<i64>,
    pub series: Option<i64>,
    pub album: Option<i64>,
}

impl TitleColumns {
    pub(super) const fn of(target: Option<GrabTarget>) -> Self {
        let none = Self {
            movie: None,
            series: None,
            album: None,
        };
        match target {
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            }) => Self {
                movie: Some(id),
                ..none
            },
            Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id,
            }) => Self {
                series: Some(id),
                ..none
            },
            Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            }) => Self {
                album: Some(id),
                ..none
            },
            None => none,
        }
    }

    pub(super) const fn of_title(kind: GrabTargetKind, id: i64) -> Self {
        Self::of(Some(GrabTarget { kind, id }))
    }

    pub(super) fn target(self, table: &str, row: i64) -> Result<Option<GrabTarget>, StorageError> {
        let named = |kind, id| Ok(Some(GrabTarget { kind, id }));
        match (self.movie, self.series, self.album) {
            (None, None, None) => Ok(None),
            (Some(id), None, None) => named(GrabTargetKind::Movie, id),
            (None, Some(id), None) => named(GrabTargetKind::Series, id),
            (None, None, Some(id)) => named(GrabTargetKind::Album, id),
            _ => Err(StorageError::MalformedData(format!(
                "{table} row {row} names more than one title"
            ))),
        }
    }
}

// On the pool or on a caller's transaction, so an item grab and its coverage
// can land together.
pub(super) async fn insert_with<'executor, E>(
    executor: E,
    grab: &NewGrab,
) -> Result<GrabRecord, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let title = TitleColumns::of(grab.media_target);
    let row = super::with_sql!(sqlx::query_as {
        GrabRow,
        r#"INSERT INTO grab_history
                   (release_id, title, indexer, indexer_id, download_client, external_id,
                    target, movie_id, series_id, album_id, status, grabbed_at, picked_by_hand,
                    picked_episode_id)
               VALUES (?1, ?2, ?3,
                       (SELECT MIN(id) FROM indexers WHERE name = ?3 HAVING COUNT(*) = 1),
                       ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
               RETURNING
                   "# + grab_row!(),
        grab.release_id,
        grab.title,
        grab.indexer,
        grab.download_client,
        grab.external_id,
        grab.target,
        title.movie,
        title.series,
        title.album,
        grab.status.as_str(),
        grab.grabbed_at,
        grab.by.is_operator(),
        grab.by.episode_id(),
    })
    .fetch_one(executor)
    .await?;
    row.into_record()
}

#[cfg(feature = "crypto")]
pub(super) async fn restart_waiting_for_client(
    conn: &mut SqliteConnection,
    client_id: i64,
    at: i64,
) -> Result<(), StorageError> {
    sqlx::query!(
        r#"UPDATE grab_history
           SET last_waiting_at = ?2
           WHERE download_client = ?1 AND status = ?3"#,
        client_id,
        at,
        GrabStatus::Grabbed.as_str(),
    )
    .execute(conn)
    .await
    .map(|_done| ())
    .map_err(StorageError::from)
}

/// The number of open grabs (rows still `grabbed`) recorded against download
/// client `client_id`, read on the caller's connection so a download-client
/// write can count and act inside one transaction.
///
/// # Errors
/// Returns [`StorageError::Query`] on a query failure.
// Its only caller is the download-client repo's open-grab guard, which sits
// behind `crypto`.
#[cfg(feature = "crypto")]
pub(super) async fn count_open_for_client(
    conn: &mut SqliteConnection,
    client_id: i64,
) -> Result<i64, StorageError> {
    sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "open!: i64" FROM grab_history
           WHERE download_client = ?1 AND status = ?2"#,
        client_id,
        GrabStatus::Grabbed.as_str(),
    )
    .fetch_one(conn)
    .await
    .map_err(StorageError::from)
}

#[cfg(test)]
mod test;
