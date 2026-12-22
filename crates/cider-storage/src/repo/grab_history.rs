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

use cider_core::{EpisodeHistoryKind, GrabStatus, GrabTargetKind, RETRY_WINDOW, RetryAtOnce};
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

const ITEM_FAILURES: &str = "WITH floor AS MATERIALIZED (
         SELECT MAX(created_at) AS at FROM track_history WHERE track_id = ?1 AND kind = ?3
     )
     SELECT COUNT(DISTINCT g.finished_at) AS streak, MAX(g.finished_at) AS streak_last
       FROM floor f
       JOIN grab_tracks c ON c.track_id = ?1
       JOIN grab_history g ON g.id = c.grab_id
      WHERE g.status = ?2 AND g.finished_at IS NOT NULL
        AND (f.at IS NULL OR f.at < g.finished_at)";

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
    /// Who chose the release.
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
    /// Who chose the release.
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

/// Imported and failed grab counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GrabOutcomes {
    /// Grabs that ended imported.
    pub imported: u32,
    /// Grabs that ended failed.
    pub failed: u32,
}

/// [`GrabOutcomes`] by the library the grabs were made for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GrabOutcomesByTarget {
    /// Movie grabs.
    pub movie: GrabOutcomes,
    /// Series grabs.
    pub series: GrabOutcomes,
    /// Album grabs.
    pub album: GrabOutcomes,
}

impl GrabOutcomesByTarget {
    /// The grabs made for a library title.
    #[must_use]
    pub fn typed(&self) -> GrabTotals {
        GrabTotals::of(&[self.movie, self.series, self.album])
    }
}

/// Imported and failed grab counts summed over several libraries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GrabTotals {
    /// Grabs that ended imported.
    pub imported: u64,
    /// Grabs that ended failed.
    pub failed: u64,
}

impl GrabTotals {
    fn of(outcomes: &[GrabOutcomes]) -> Self {
        outcomes.iter().fold(Self::default(), |sum, outcome| Self {
            imported: sum.imported + u64::from(outcome.imported),
            failed: sum.failed + u64::from(outcome.failed),
        })
    }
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

    /// The most recent grab on download client `download_client` whose handle
    /// is `external_id`, or `None` when that client has none.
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
        let row = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE download_client = ?1 AND external_id = ?2
               ORDER BY grabbed_at DESC, id DESC
               LIMIT 1"#,
            download_client,
            external_id,
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(GrabRow::into_record).transpose()
    }

    /// Resolve each of `external_ids` to the typed [`GrabTarget`] of its most
    /// recent grab, keyed by the handle id. A handle with no grab row, or whose
    /// most recent grab recorded no media target (a raw-search grab), is absent
    /// from the map. An empty slice returns an empty map without touching the
    /// database.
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
        builder.push(") ORDER BY grabbed_at DESC, id DESC");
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

    /// Take the one timed-out-file retry of the newest grab on download client
    /// `download_client`'s handle `external_id`, stamping it at Unix-seconds
    /// `at`: `true` when this call took it, `false` when that grab already had
    /// its retry, is no longer open, or does not exist.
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
                   WHERE download_client = ?1 AND external_id = ?2
                   ORDER BY grabbed_at DESC, id DESC
                   LIMIT 1
               )
                 AND status = ?4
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

    /// Flip every still-open (`grabbed`) grab on download client
    /// `download_client`'s handle `external_id` to `imported`, ended at `at`
    /// (Unix seconds); a pair with no open grab is a no-op. Terminal rows and
    /// another client's grabs on the same handle are left alone.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn mark_imported_by_client_handle(
        &self,
        download_client: i64,
        external_id: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        // qBittorrent dedups two grabs of one release onto one info-hash, so a
        // handle can carry two open rows; flipping only one strands the other.
        sqlx::query!(
            r#"UPDATE grab_history
               SET status = ?3, finished_at = ?5
               WHERE download_client = ?1 AND external_id = ?2 AND status = ?4"#,
            download_client,
            external_id,
            GrabStatus::Imported.as_str(),
            GrabStatus::Grabbed.as_str(),
            at,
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
        reason: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        self.fail_handle(download_client, external_id, reason, at, false)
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
        reason: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        self.fail_handle(download_client, external_id, reason, at, true)
            .await
    }

    async fn fail_handle(
        &self,
        download_client: i64,
        external_id: &str,
        reason: &str,
        at: i64,
        retry_at_once: bool,
    ) -> Result<(), StorageError> {
        let reason = redact::sanitize_failure_reason(reason);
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
    pub async fn fail_by_id(&self, id: i64, reason: &str, at: i64) -> Result<(), StorageError> {
        let reason = redact::sanitize_failure_reason(reason);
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

    /// How the grabs made for a library title that ended at or after `since`
    /// (Unix seconds) ended, by that library.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure or on a count past
    /// `u32`.
    pub async fn outcomes_since(&self, since: i64) -> Result<GrabOutcomesByTarget, StorageError> {
        let row = sqlx::query!(
            r#"SELECT COUNT(movie_id) FILTER (WHERE status = ?2) AS "movie_imported!: i64",
                      COUNT(movie_id) FILTER (WHERE status = ?3) AS "movie_failed!: i64",
                      COUNT(series_id) FILTER (WHERE status = ?2) AS "series_imported!: i64",
                      COUNT(series_id) FILTER (WHERE status = ?3) AS "series_failed!: i64",
                      COUNT(album_id) FILTER (WHERE status = ?2) AS "album_imported!: i64",
                      COUNT(album_id) FILTER (WHERE status = ?3) AS "album_failed!: i64"
               FROM grab_history
               WHERE finished_at >= ?1 AND status IN (?2, ?3)"#,
            since,
            GrabStatus::Imported.as_str(),
            GrabStatus::Failed.as_str(),
        )
        .fetch_one(self.pool.read())
        .await?;
        let outcomes = |imported: i64, failed: i64| -> Result<GrabOutcomes, StorageError> {
            Ok(GrabOutcomes {
                imported: u32::try_from(imported).map_err(StorageError::decode)?,
                failed: u32::try_from(failed).map_err(StorageError::decode)?,
            })
        };
        Ok(GrabOutcomesByTarget {
            movie: outcomes(row.movie_imported, row.movie_failed)?,
            series: outcomes(row.series_imported, row.series_failed)?,
            album: outcomes(row.album_imported, row.album_failed)?,
        })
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
    /// `(download_client, external_id)` pair reads `failed`. A handle with no
    /// grab on that client, or whose newest grab is open (`grabbed`) or
    /// `imported`, is absent. An empty slice returns an empty set without
    /// touching the database.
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
    /// series.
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
            "SELECT external_id, status, movie_id IS NOT NULL OR series_id IS NOT NULL AS video \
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
        for row in rows {
            newest
                .entry(row.try_get("external_id")?)
                .or_insert((row.try_get("status")?, row.try_get("video")?));
        }
        Ok(newest
            .into_iter()
            .filter(|(_external_id, (status, video))| {
                status == GrabStatus::Failed.as_str() && (naming == NewestFailed::Any || *video)
            })
            .map(|(external_id, _newest)| external_id)
            .collect())
    }

    /// The most recent `imported` grab recorded for a typed library target, or
    /// `None` when the target has none.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure, or
    /// [`StorageError::MalformedData`] on a row naming more than one title or an
    /// unknown status.
    pub async fn latest_imported_for_target(
        &self,
        target_kind: GrabTargetKind,
        target_id: i64,
    ) -> Result<Option<GrabRecord>, StorageError> {
        let title = TitleColumns::of_title(target_kind, target_id);
        let row = super::with_sql!(sqlx::query_as {
            GrabRow,
            r#"SELECT
                   "# + grab_row!() + r#"
               FROM grab_history
               WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3) AND status = ?4
               ORDER BY grabbed_at DESC, id DESC
               LIMIT 1"#,
            title.movie,
            title.series,
            title.album,
            GrabStatus::Imported.as_str(),
        })
        .fetch_optional(self.pool.read())
        .await?;
        row.map(GrabRow::into_record).transpose()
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
    /// none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn item_failures(&self, track_id: i64) -> Result<ConsecutiveFailures, StorageError> {
        let streak = sqlx::query_as::<_, StoredStreak>(ITEM_FAILURES)
            .bind(track_id)
            .bind(GrabStatus::Failed.as_str())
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
    /// failed in the 14 days before `now` (Unix seconds).
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn failed_item_releases(
        &self,
        track_id: i64,
        now: i64,
    ) -> Result<Vec<String>, StorageError> {
        sqlx::query_scalar(
            "SELECT DISTINCT g.release_id
               FROM grab_tracks c JOIN grab_history g ON g.id = c.grab_id
              WHERE c.track_id = ?1 AND g.status = ?2 AND g.finished_at > ?3
              ORDER BY g.release_id",
        )
        .bind(track_id)
        .bind(GrabStatus::Failed.as_str())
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
        sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM grab_history")
            .fetch_one(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The downloads of the open grabs on the enabled clients.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn open_downloads(&self) -> Result<Vec<OpenDownload>, StorageError> {
        let rows: Vec<(i64, i64, String)> = sqlx::query_as(
            "SELECT g.id, g.download_client, g.external_id
               FROM grab_history g
               JOIN download_clients c ON c.id = g.download_client AND c.enabled
              WHERE g.status = ?1 AND g.external_id IS NOT NULL",
        )
        .bind(GrabStatus::Grabbed.as_str())
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(grab_id, download_client, external_id)| OpenDownload {
                grab_id,
                download_client,
                external_id,
            })
            .collect())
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{GrabStatus, GrabTargetKind, MediaType};

    use super::{
        GrabRecord, GrabTarget, GrabbedBy, MatcherVersion, NewGrab, OpenDownload, OpenGrabTarget,
        RetryScope,
    };
    use crate::error::StorageError;
    use crate::repo::{NewEpisode, NewSeason};
    use crate::storage::Storage;
    use crate::test_util::{Placement, TestStorage, at, new_series, seed_title, storage};
    use std::collections::{BTreeSet, HashMap, HashSet};

    #[tokio::test]
    async fn a_grab_row_with_an_unknown_status_fails_to_decode() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let grab = storage
            .grab_history()
            .insert(&sample("rid-unknown"))
            .await
            .expect("insert");
        sqlx::query("UPDATE grab_history SET status = 'downloading' WHERE id = ?1")
            .bind(grab.id)
            .execute(storage.pool().write())
            .await
            .expect("the status is rewritten");

        let read = storage.grab_history().by_id(grab.id).await;

        assert!(
            matches!(read, Err(StorageError::MalformedData(_))),
            "a status the lifecycle never writes is malformed data, read as {read:?}",
        );
    }

    #[tokio::test]
    async fn a_grab_records_the_indexer_one_indexer_carries_its_label_for() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (4, 'primary', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 10, 1),
                    (5, 'shared', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 20, 2),
                    (6, 'shared', 'torznab', 'http://c.example/', '[\"2040\"]', 1, 30, 3)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the indexers are seeded");
        for label in [Some("primary"), Some("shared"), Some("gone"), None] {
            let grab = NewGrab {
                indexer: label.map(str::to_owned),
                ..sample(&format!("rid-{label:?}"))
            };
            storage.grab_history().insert(&grab).await.expect("insert");
        }

        let recorded: Vec<Option<i64>> =
            sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
                .fetch_all(storage.pool().read())
                .await
                .expect("the indexer ids read");
        assert_eq!(
            vec![Some(4), None, None, None],
            recorded,
            "only a label exactly one indexer carries records that indexer's id",
        );
    }

    #[tokio::test]
    async fn imported_grabs_are_counted_by_the_indexer_they_were_recorded_on() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (4, 'primary', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 10, 1),
                    (5, 'other', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 20, 2)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the indexers are seeded");
        for (label, status) in [
            ("primary", GrabStatus::Imported),
            ("primary", GrabStatus::Imported),
            ("primary", GrabStatus::Failed),
            ("primary", GrabStatus::Grabbed),
            ("other", GrabStatus::Failed),
            ("gone", GrabStatus::Imported),
        ] {
            let grab = NewGrab {
                indexer: Some(label.to_owned()),
                status,
                ..sample(&format!("rid-{label}-{}", status.as_str()))
            };
            storage.grab_history().insert(&grab).await.expect("insert");
        }

        let counted = storage
            .grab_history()
            .imported_by_indexer()
            .await
            .expect("the imports are counted");
        assert_eq!(
            HashMap::from([(4, 2)]),
            counted,
            "only imported grabs count, each under the indexer it was recorded on",
        );
    }

    #[tokio::test]
    async fn a_grab_row_cannot_name_two_titles() {
        let TestStorage { storage, dir: _dir } = storage().await;
        for (kind, id) in [(GrabTargetKind::Movie, 7), (GrabTargetKind::Album, 5)] {
            seed_title(&storage, GrabTarget { kind, id }).await;
        }
        let mut refusals = Vec::new();
        for (table, row) in [
            (
                "grab_history",
                "INSERT INTO grab_history
                     (release_id, title, download_client, status, grabbed_at, movie_id, album_id)
                 VALUES ('rid', 'Release', 1, 'grabbed', 1, 7, 5)",
            ),
            (
                "download_blocklist",
                "INSERT INTO download_blocklist
                     (release_id, reason, blocklisted_at, movie_id, album_id)
                 VALUES ('rid', 'unusable', 1, 7, 5)",
            ),
            (
                "grab_refusal",
                "INSERT INTO grab_refusal (release_id, reason, refused_at, movie_id, album_id)
                 VALUES ('rid', 'refused', 1, 7, 5)",
            ),
        ] {
            let refused = sqlx::query(row)
                .execute(storage.pool().write())
                .await
                .expect_err("a row naming a movie and an album is refused");
            refusals.push(refused.to_string().contains(&format!("{table}_one_target")));
        }
        assert_eq!(
            vec![true; 3],
            refusals,
            "each table's CHECK refuses a row naming two titles",
        );
    }

    async fn plan_searches(storage: &Storage, query: &str) -> bool {
        let steps: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
                .fetch_all(storage.pool().read())
                .await
                .expect("the query plan reads");
        steps
            .iter()
            .filter(|(_, _, _, detail)| detail.contains("grab_history"))
            .all(|(_, _, _, detail)| detail.starts_with("SEARCH"))
    }

    #[tokio::test]
    async fn the_client_handle_and_target_reads_use_an_index() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mut searched = Vec::new();
        for query in [
            "SELECT id FROM grab_history WHERE download_client = ?1 AND external_id = ?2
             ORDER BY grabbed_at DESC, id DESC LIMIT 1",
            "SELECT id FROM grab_history WHERE external_id IN (?1, ?2)",
            "SELECT id FROM grab_history
             WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3) AND status = ?4",
            "SELECT id FROM grab_history WHERE album_id = ?1 AND matcher_version >= ?2",
        ] {
            searched.push((query, plan_searches(&storage, query).await));
        }
        assert_eq!(
            searched
                .iter()
                .map(|(query, _)| (*query, true))
                .collect::<Vec<_>>(),
            searched,
            "every read by client handle or by title searches an index",
        );
    }

    fn sample(release_id: &str) -> NewGrab {
        NewGrab {
            release_id: release_id.to_owned(),
            title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
            indexer: Some("primary".to_owned()),
            download_client: 1,
            external_id: Some("deadbeef".to_owned()),
            target: Some("movies".to_owned()),
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 100,
        }
    }

    #[tokio::test]
    async fn a_grab_keeps_who_chose_its_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let episode = seed_an_episode(&storage).await;
        let chosen = [
            GrabbedBy::Operator { episode_id: None },
            GrabbedBy::Operator {
                episode_id: Some(episode),
            },
            GrabbedBy::Cider,
        ];
        let mut stored = Vec::new();
        for by in chosen {
            let id = repo
                .insert(&NewGrab {
                    by,
                    ..sample("rid-1")
                })
                .await
                .expect("insert")
                .id;
            stored.push(
                repo.by_id(id)
                    .await
                    .expect("the grab reads")
                    .expect("the grab is stored")
                    .by,
            );
        }

        assert_eq!(
            chosen.to_vec(),
            stored,
            "a pick from a release list reads back as the operator's, with the episode whose list \
             it was, any other as cider's",
        );
    }

    #[tokio::test]
    async fn a_pick_of_an_episode_that_is_gone_stays_the_operator_s_and_names_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode = seed_an_episode(&storage).await;
        let picked = storage
            .grab_history()
            .insert(&NewGrab {
                by: GrabbedBy::Operator {
                    episode_id: Some(episode),
                },
                ..sample("rid-1")
            })
            .await
            .expect("insert");
        sqlx::query("DELETE FROM episodes WHERE id = ?1")
            .bind(episode)
            .execute(storage.pool().write())
            .await
            .expect("the episode goes");

        let read = storage
            .grab_history()
            .by_id(picked.id)
            .await
            .expect("the grab reads")
            .expect("the grab is kept");

        assert_eq!(
            GrabbedBy::Operator { episode_id: None },
            read.by,
            "the grab outlives the episode it was picked for",
        );
    }

    async fn seed_an_episode(storage: &Storage) -> i64 {
        let placement = Placement::on_seeded_profile(storage, MediaType::Tv, "/data/tv").await;
        let series = storage
            .series()
            .create(&new_series(81_189, "Breaking Bad", placement))
            .await
            .expect("the series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 3,
                monitored: true,
            })
            .await
            .expect("the season");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 7,
                absolute_number: None,
                title: None,
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("the episode")
            .id
    }

    #[test]
    fn only_the_open_status_reads_as_non_terminal() {
        let statuses = [
            GrabStatus::Grabbed,
            GrabStatus::Imported,
            GrabStatus::Failed,
        ];

        assert_eq!(
            [false, true, true],
            statuses.map(|status| GrabRecord {
                status,
                ..decoded_sample()
            }
            .is_terminal()),
            "a grabbed row is the one open state",
        );
    }

    #[test]
    fn only_the_failed_status_reads_as_failed() {
        let statuses = [
            GrabStatus::Grabbed,
            GrabStatus::Imported,
            GrabStatus::Failed,
        ];

        assert_eq!(
            [false, false, true],
            statuses.map(|status| GrabRecord {
                status,
                ..decoded_sample()
            }
            .is_failed()),
            "only a retired grab reads as failed",
        );
    }

    fn decoded_sample() -> GrabRecord {
        GrabRecord {
            id: 1,
            release_id: "rid-1".to_owned(),
            title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some("deadbeef".to_owned()),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 100,
            last_progress_at: None,
            last_waiting_at: None,
            failure_reason: None,
        }
    }

    #[tokio::test]
    async fn a_hand_import_settles_an_open_or_failed_grab_as_imported_and_clears_its_reason() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut ids = Vec::new();
        for (release, status) in [
            ("open", GrabStatus::Grabbed),
            ("failed", GrabStatus::Failed),
            ("done", GrabStatus::Imported),
        ] {
            let grab = repo
                .insert(&NewGrab {
                    status,
                    ..sample(release)
                })
                .await
                .expect("insert");
            ids.push(grab.id);
        }
        sqlx::query("UPDATE grab_history SET failure_reason = 'refused' WHERE id = ?1")
            .bind(ids[1])
            .execute(storage.pool().write())
            .await
            .expect("record a reason");
        for id in &ids {
            repo.mark_imported_by_hand(*id, 1_000)
                .await
                .expect("settle");
        }
        repo.mark_imported_by_hand(ids[2] + 100, 1_000)
            .await
            .expect("an absent id is a no-op");

        let mut settled = Vec::new();
        for id in &ids {
            let grab = repo.by_id(*id).await.expect("read").expect("row");
            settled.push((grab.status, grab.failure_reason));
        }
        assert_eq!(
            vec![(GrabStatus::Imported, None); 3],
            settled,
            "an open and a failed grab settle as imported with no failure reason; an \
             imported grab stays imported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_open_downloads_are_the_enabled_clients_open_grabs_with_a_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        sqlx::query(
            "INSERT INTO download_clients (id, name, kind, url, auth_kind, enabled, created_at)
             VALUES (1, 'on', 'qbittorrent', 'http://a.example/', 'subnet', 1, 1),
                    (2, 'off', 'qbittorrent', 'http://b.example/', 'subnet', 0, 1)",
        )
        .execute(storage.pool().write())
        .await
        .expect("the clients are seeded");
        let repo = storage.grab_history();
        let before = repo.newest_id().await.expect("no grab yet");
        for (client, handle, status) in [
            (1, Some("open"), GrabStatus::Grabbed),
            (1, None, GrabStatus::Grabbed),
            (1, Some("done"), GrabStatus::Imported),
            (2, Some("switched-off"), GrabStatus::Grabbed),
        ] {
            let grab = NewGrab {
                download_client: client,
                external_id: handle.map(str::to_owned),
                status,
                ..sample(&format!("rid-{client}-{handle:?}"))
            };
            repo.insert(&grab).await.expect("insert");
        }

        assert_eq!(
            (
                0,
                4,
                vec![OpenDownload {
                    grab_id: 1,
                    download_client: 1,
                    external_id: "open".to_owned(),
                }],
            ),
            (
                before,
                repo.newest_id().await.expect("the newest grab"),
                repo.open_downloads().await.expect("the open downloads"),
            ),
        );
    }

    #[tokio::test]
    async fn open_grab_targets_projects_open_typed_grabs_only() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 9,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 8,
            },
        )
        .await;
        let repo = storage.grab_history();

        let mut movie_grab = sample("rid-movie");
        movie_grab.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        });
        movie_grab.external_id = Some("hash-movie".to_owned());
        repo.insert(&movie_grab).await.expect("movie grab");

        let mut album_grab = sample("rid-album");
        album_grab.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: 9,
        });
        album_grab.external_id = Some("hash-album".to_owned());
        repo.insert(&album_grab).await.expect("album grab");

        // A terminal (imported) grab is no longer downloading — excluded.
        let mut terminal = sample("rid-done");
        terminal.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 8,
        });
        terminal.external_id = Some("hash-done".to_owned());
        terminal.status = GrabStatus::Imported;
        repo.insert(&terminal).await.expect("terminal grab");

        // An untargeted open grab (raw /api/grab, no library entity) — excluded.
        let mut untargeted = sample("rid-untargeted");
        untargeted.media_target = None;
        repo.insert(&untargeted).await.expect("untargeted grab");

        let targets: BTreeSet<OpenGrabTarget> = repo
            .open_grab_targets()
            .await
            .expect("open grab targets")
            .into_iter()
            .collect();
        let expected: BTreeSet<OpenGrabTarget> = [
            OpenGrabTarget {
                kind: GrabTargetKind::Movie,
                target_id: 7,
                external_id: Some("hash-movie".to_owned()),
            },
            OpenGrabTarget {
                kind: GrabTargetKind::Album,
                target_id: 9,
                external_id: Some("hash-album".to_owned()),
            },
        ]
        .into_iter()
        .collect();
        assert_eq!(
            expected, targets,
            "only the two open, typed grabs are projected with their handles",
        );
    }

    #[tokio::test]
    async fn fresh_grab_has_no_last_progress_then_touch_records_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let created = repo.insert(&sample("rid-prog")).await.expect("insert");
        assert_eq!(
            None, created.last_progress_at,
            "a freshly recorded grab has not yet been observed making progress",
        );

        // The poll observes a downloaded-bytes increase and stamps the timestamp.
        repo.touch_progress(1, "deadbeef", 500)
            .await
            .expect("touch_progress");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some(500), loaded.last_progress_at);

        // A later observed increase advances it.
        repo.touch_progress(1, "deadbeef", 750)
            .await
            .expect("touch_progress");
        let advanced = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(Some(750), advanced.last_progress_at);
    }

    #[tokio::test]
    async fn touch_progress_stamps_every_open_grab_sharing_the_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut first = sample("rid-old");
        first.external_id = Some("hash-shared".to_owned());
        first.grabbed_at = 100;
        let first = repo.insert(&first).await.expect("first");
        let mut second = sample("rid-new");
        second.external_id = Some("hash-shared".to_owned());
        second.grabbed_at = 200;
        let second = repo.insert(&second).await.expect("second");

        repo.touch_progress(1, "hash-shared", 999)
            .await
            .expect("touch_progress");

        let mut stamps = Vec::new();
        for id in [first.id, second.id] {
            stamps.push(
                repo.by_id(id)
                    .await
                    .expect("by_id")
                    .expect("some")
                    .last_progress_at,
            );
        }
        assert_eq!(
            vec![Some(999), Some(999)],
            stamps,
            "both open grabs on the one download see its progress, so the older is never judged stalled",
        );
    }

    #[tokio::test]
    async fn touch_waiting_stamps_every_open_grab_sharing_the_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut first = sample("rid-old");
        first.external_id = Some("hash-shared".to_owned());
        first.grabbed_at = 100;
        let first = repo.insert(&first).await.expect("first");
        let mut second = sample("rid-new");
        second.external_id = Some("hash-shared".to_owned());
        second.grabbed_at = 200;
        let second = repo.insert(&second).await.expect("second");

        repo.touch_waiting(1, "hash-shared", 999)
            .await
            .expect("touch_waiting");

        let mut stamps = Vec::new();
        for id in [first.id, second.id] {
            stamps.push(
                repo.by_id(id)
                    .await
                    .expect("by_id")
                    .expect("some")
                    .last_waiting_at,
            );
        }
        assert_eq!(
            vec![Some(999), Some(999)],
            stamps,
            "a paused download restarts the stall clock of every open grab on it",
        );
    }

    #[tokio::test]
    async fn the_progress_stamps_skip_a_retired_grab_on_the_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut open = sample("rid-open");
        open.external_id = Some("hash-shared".to_owned());
        open.grabbed_at = 100;
        let open = repo.insert(&open).await.expect("open");
        let mut retired = sample("rid-retired");
        retired.external_id = Some("hash-shared".to_owned());
        retired.grabbed_at = 200;
        retired.status = GrabStatus::Failed;
        let retired = repo.insert(&retired).await.expect("retired");

        repo.touch_progress(1, "hash-shared", 500)
            .await
            .expect("touch_progress");
        repo.touch_waiting(1, "hash-shared", 600)
            .await
            .expect("touch_waiting");

        let mut stamps = Vec::new();
        for id in [open.id, retired.id] {
            let row = repo.by_id(id).await.expect("by_id").expect("some");
            stamps.push((row.last_progress_at, row.last_waiting_at));
        }
        assert_eq!(
            vec![(Some(500), Some(600)), (None, None)],
            stamps,
            "the open grab takes both stamps; the newer retired one on the same download takes none",
        );
    }

    #[tokio::test]
    async fn touch_progress_for_unknown_handle_is_a_noop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .grab_history()
            .touch_progress(1, "never-grabbed", 100)
            .await
            .expect("touch on a handle cider never grabbed is a quiet no-op");
    }

    #[tokio::test]
    async fn a_waiting_read_is_kept_apart_from_download_progress() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let created = repo.insert(&sample("rid-wait")).await.expect("insert");

        repo.touch_progress(1, "deadbeef", 500)
            .await
            .expect("touch_progress");
        repo.touch_waiting(1, "deadbeef", 900)
            .await
            .expect("touch_waiting");

        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(
            (Some(500), Some(900)),
            (loaded.last_progress_at, loaded.last_waiting_at),
            "reading the grab waiting never moves when its bytes last advanced",
        );
    }

    #[tokio::test]
    async fn an_open_grab_takes_its_timeout_retry_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        repo.insert(&sample("rid-retry")).await.expect("insert");
        let mut retired = sample("rid-retired");
        retired.external_id = Some("hash-retired".to_owned());
        retired.status = GrabStatus::Failed;
        repo.insert(&retired).await.expect("insert retired");

        let taken = [
            repo.take_timeout_retry(1, "deadbeef", 100)
                .await
                .expect("first"),
            repo.take_timeout_retry(1, "deadbeef", 200)
                .await
                .expect("second"),
            repo.take_timeout_retry(1, "hash-retired", 100)
                .await
                .expect("retired"),
            repo.take_timeout_retry(1, "never-grabbed", 100)
                .await
                .expect("unknown"),
        ];
        assert_eq!(
            [true, false, false, false],
            taken,
            "only an open grab takes its retry, and only once",
        );
    }

    #[tokio::test]
    async fn insert_then_round_trips_by_id() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let created = repo.insert(&sample("rid-1")).await.expect("insert");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created, loaded);
        assert_eq!("rid-1", loaded.release_id);
        assert_eq!(Some("deadbeef".to_owned()), loaded.external_id);
        assert_eq!(None, loaded.media_target, "no typed target on this sample");
    }

    #[tokio::test]
    async fn list_orders_most_recent_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut older = sample("old");
        older.grabbed_at = 100;
        let older = repo.insert(&older).await.expect("older");
        let mut newer = sample("new");
        newer.grabbed_at = 200;
        let newer = repo.insert(&newer).await.expect("newer");

        let listed = repo.list().await.expect("list");
        assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
    }

    #[tokio::test]
    async fn by_id_absent_is_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        assert_eq!(
            None,
            storage.grab_history().by_id(9_999).await.expect("by_id"),
        );
    }

    #[tokio::test]
    async fn typed_target_round_trips() {
        // A grab recorded for movie row 23 round-trips its typed target through
        // the `movie_id` column.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 23,
            },
        )
        .await;
        let repo = storage.grab_history();
        let mut grab = sample("rid-target");
        grab.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        });
        let created = repo.insert(&grab).await.expect("insert");
        assert_eq!(
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 23,
            }),
            created.media_target,
        );
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(created.media_target, loaded.media_target);
    }

    #[tokio::test]
    async fn by_external_id_returns_latest_grab_for_a_handle() {
        // The import loop resolves a completed download to its target by the
        // client-side handle; a re-grab onto the same handle must resolve to the
        // most recent recorded target.
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 23,
            },
        )
        .await;
        let repo = storage.grab_history();
        let mut first = sample("rid-first");
        first.external_id = Some("hash-shared".to_owned());
        first.grabbed_at = 100;
        first.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        });
        repo.insert(&first).await.expect("first");
        let mut second = sample("rid-second");
        second.external_id = Some("hash-shared".to_owned());
        second.grabbed_at = 200;
        second.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        });
        repo.insert(&second).await.expect("second");

        let found = repo
            .by_external_id("hash-shared")
            .await
            .expect("by_external_id")
            .expect("some");
        assert_eq!("rid-second", found.release_id, "newest grab wins");
        assert_eq!(
            Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 23,
            }),
            found.media_target,
        );

        assert_eq!(
            None,
            repo.by_external_id("nonexistent")
                .await
                .expect("by_external_id"),
        );
    }

    #[tokio::test]
    async fn media_targets_for_resolves_the_latest_target_per_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 1,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: 9,
            },
        )
        .await;
        let repo = storage.grab_history();

        // A handle whose grab targets a movie.
        let mut movie = sample("rid-movie");
        movie.external_id = Some("h-movie".to_owned());
        movie.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        });
        repo.insert(&movie).await.expect("movie grab");

        // A re-grabbed handle: the older grab targets a movie, the newer a
        // series — the newest must win, matching `by_external_id`.
        let mut old = sample("rid-old");
        old.external_id = Some("h-regrab".to_owned());
        old.grabbed_at = 100;
        old.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 1,
        });
        repo.insert(&old).await.expect("old grab");
        let mut new = sample("rid-new");
        new.external_id = Some("h-regrab".to_owned());
        new.grabbed_at = 200;
        new.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: 9,
        });
        repo.insert(&new).await.expect("new grab");

        // A raw-search grab with no typed target is not resolvable.
        let mut raw = sample("rid-raw");
        raw.external_id = Some("h-raw".to_owned());
        raw.media_target = None;
        repo.insert(&raw).await.expect("raw grab");

        let resolved = repo
            .media_targets_for(&[
                "h-movie".to_owned(),
                "h-regrab".to_owned(),
                "h-raw".to_owned(),
                "h-never".to_owned(),
            ])
            .await
            .expect("media_targets_for");

        assert_eq!(
            Some(&GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            }),
            resolved.get("h-movie"),
        );
        assert_eq!(
            Some(&GrabTarget {
                kind: GrabTargetKind::Series,
                id: 9,
            }),
            resolved.get("h-regrab"),
            "the newest grab for a re-grabbed handle wins",
        );
        assert!(
            !resolved.contains_key("h-raw"),
            "a grab with no typed target is absent from the map",
        );
        assert!(
            !resolved.contains_key("h-never"),
            "a handle cider never grabbed is absent from the map",
        );
        assert_eq!(2, resolved.len());
    }

    #[tokio::test]
    async fn media_targets_for_empty_slice_touches_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let resolved = storage
            .grab_history()
            .media_targets_for(&[])
            .await
            .expect("media_targets_for");
        assert!(resolved.is_empty());
    }

    #[tokio::test]
    async fn mark_status_transitions_the_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let created = repo.insert(&sample("rid-mark")).await.expect("insert");
        assert_eq!(GrabStatus::Grabbed, created.status);
        repo.mark_status(created.id, GrabStatus::Imported, 1_000)
            .await
            .expect("mark_status");
        let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
        assert_eq!(GrabStatus::Imported, loaded.status);
    }

    #[tokio::test]
    async fn mark_status_for_unknown_id_is_a_noop() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .grab_history()
            .mark_status(9_999, GrabStatus::Failed, 1_000)
            .await
            .expect("marking an absent id is a quiet no-op");
    }

    async fn finished_at(storage: &Storage, id: i64) -> Option<i64> {
        sqlx::query_scalar("SELECT finished_at FROM grab_history WHERE id = ?1")
            .bind(id)
            .fetch_one(storage.pool().read())
            .await
            .expect("the grab reads")
    }

    async fn insert_open_on(storage: &Storage, handle: &str) -> i64 {
        let mut grab = sample(&format!("rid-{handle}"));
        grab.external_id = Some(handle.to_owned());
        storage
            .grab_history()
            .insert(&grab)
            .await
            .expect("insert")
            .id
    }

    #[tokio::test]
    async fn each_writer_that_ends_a_grab_dates_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut ids = Vec::new();
        for handle in [
            "h-status",
            "h-handle",
            "h-fail-handle",
            "h-fail-id",
            "h-hand",
        ] {
            ids.push(insert_open_on(&storage, handle).await);
        }

        repo.mark_status(ids[0], GrabStatus::Imported, 201)
            .await
            .expect("mark_status");
        repo.mark_imported_by_client_handle(1, "h-handle", 202)
            .await
            .expect("mark_imported_by_client_handle");
        repo.fail_by_client_handle(1, "h-fail-handle", "stalled", 203)
            .await
            .expect("fail_by_client_handle");
        repo.fail_by_id(ids[3], "vanished", 204)
            .await
            .expect("fail_by_id");
        repo.mark_imported_by_hand(ids[4], 205)
            .await
            .expect("mark_imported_by_hand");
        let mut ended = Vec::new();
        for id in &ids {
            ended.push(finished_at(&storage, *id).await);
        }

        assert_eq!(
            vec![Some(201), Some(202), Some(203), Some(204), Some(205)],
            ended,
            "each writer that ends a grab dates it at the time it was given",
        );
    }

    #[tokio::test]
    async fn a_write_that_ends_no_grab_keeps_its_end() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let id = insert_open_on(&storage, "h-ended").await;
        repo.mark_imported_by_client_handle(1, "h-ended", 300)
            .await
            .expect("import");

        repo.fail_by_client_handle(1, "h-ended", "stalled", 400)
            .await
            .expect("a terminal grab is not retired");
        repo.fail_by_id(id, "vanished", 500)
            .await
            .expect("a terminal grab is not retired");
        repo.mark_imported_by_client_handle(1, "h-ended", 600)
            .await
            .expect("a terminal grab is not flipped");

        assert_eq!(
            Some(300),
            finished_at(&storage, id).await,
            "a write that ends no grab keeps the end it has",
        );
    }

    #[tokio::test]
    async fn a_hand_import_of_a_failed_grab_dates_it_anew() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let id = insert_open_on(&storage, "h-refused").await;
        repo.fail_by_id(id, "matched no track", 300)
            .await
            .expect("retire");

        repo.mark_imported_by_hand(id, 400)
            .await
            .expect("hand import");

        assert_eq!(
            Some(400),
            finished_at(&storage, id).await,
            "a failed grab imported by hand ends again at the hand import",
        );
    }

    #[tokio::test]
    async fn outcomes_since_counts_the_grabs_that_ended_from_then_on_by_target() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 9,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        let repo = storage.grab_history();
        let album = Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: 9,
        });
        let movie = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        });
        for (handle, target, status, at) in [
            ("h-album-early", album, GrabStatus::Failed, 500),
            ("h-album-late", album, GrabStatus::Failed, 1_000),
            ("h-album-imported", album, GrabStatus::Imported, 1_500),
            ("h-movie", movie, GrabStatus::Imported, 1_500),
            ("h-raw", None, GrabStatus::Failed, 1_200),
        ] {
            let mut grab = sample(&format!("rid-{handle}"));
            grab.external_id = Some(handle.to_owned());
            grab.media_target = target;
            let id = repo.insert(&grab).await.expect("insert").id;
            repo.mark_status(id, status, at).await.expect("end");
        }
        insert_open_on(&storage, "h-open").await;

        let outcomes = repo.outcomes_since(1_000).await.expect("outcomes");

        assert_eq!(
            super::GrabOutcomesByTarget {
                movie: super::GrabOutcomes {
                    imported: 1,
                    failed: 0,
                },
                series: super::GrabOutcomes::default(),
                album: super::GrabOutcomes {
                    imported: 1,
                    failed: 1,
                },
            },
            outcomes,
            "only grabs made for a title that ended at or after the window's start count, by \
             target and by how they ended; an open or untargeted grab never does",
        );
    }

    #[tokio::test]
    async fn stuck_lists_open_grabs_whose_bytes_have_not_moved_since_the_bound() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut stuck = sample("rid-stuck");
        stuck.external_id = Some("h-stuck".to_owned());
        stuck.grabbed_at = 100;
        let stuck = repo.insert(&stuck).await.expect("insert").id;
        let mut moving = sample("rid-moving");
        moving.external_id = Some("h-moving".to_owned());
        moving.grabbed_at = 100;
        repo.insert(&moving).await.expect("insert");
        repo.touch_progress(1, "h-moving", 900)
            .await
            .expect("progress");
        let mut fresh = sample("rid-fresh");
        fresh.external_id = Some("h-fresh".to_owned());
        fresh.grabbed_at = 900;
        repo.insert(&fresh).await.expect("insert");

        let listed = repo.stuck(500).await.expect("stuck");

        assert_eq!(
            vec![super::StuckGrab {
                grab_id: stuck,
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                target: None,
                client: None,
                external_id: Some("h-stuck".to_owned()),
                grabbed_at: 100,
                last_progress_at: None,
            }],
            listed,
            "an open grab is stuck when its bytes last moved, or it was grabbed, before \
             the bound",
        );
    }

    #[tokio::test]
    async fn latest_imported_for_target_narrows_by_status_kind_and_recency() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 8,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 7,
            },
        )
        .await;
        let repo = storage.grab_history();
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        };

        // Still open — not a landed release.
        let mut open = sample("rid-open");
        open.media_target = Some(movie);
        open.external_id = Some("hash-open".to_owned());
        open.grabbed_at = 9_000;
        repo.insert(&open).await.expect("open");

        // Another target's landed grab must not leak across.
        let mut other = sample("rid-other-target");
        other.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 8,
        });
        other.external_id = Some("hash-other".to_owned());
        other.status = GrabStatus::Imported;
        other.grabbed_at = 9_500;
        repo.insert(&other).await.expect("other target");

        for (release_id, handle, grabbed_at) in [
            ("rid-old", "hash-old", 1_000),
            ("rid-new", "hash-new", 2_000),
        ] {
            let mut landed = sample(release_id);
            landed.media_target = Some(movie);
            landed.external_id = Some(handle.to_owned());
            landed.status = GrabStatus::Imported;
            landed.grabbed_at = grabbed_at;
            repo.insert(&landed).await.expect("landed");
        }

        let found = repo
            .latest_imported_for_target(GrabTargetKind::Movie, 7)
            .await
            .expect("query")
            .expect("a landed grab");
        assert_eq!("rid-new", found.release_id, "most recent imported wins");

        assert_eq!(
            None,
            repo.latest_imported_for_target(GrabTargetKind::Album, 7)
                .await
                .expect("query"),
            "the target kind is part of the key",
        );
    }

    #[tokio::test]
    async fn for_target_lists_the_targets_grabs_in_every_status_newest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 8,
            },
        )
        .await;
        let repo = storage.grab_history();
        let movie = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        };
        for (release_id, status, grabbed_at) in [
            ("rid-old", GrabStatus::Failed, 1_000),
            ("rid-new", GrabStatus::Grabbed, 3_000),
            ("rid-mid", GrabStatus::Imported, 2_000),
        ] {
            let mut grab = sample(release_id);
            grab.media_target = Some(movie);
            grab.status = status;
            grab.grabbed_at = grabbed_at;
            repo.insert(&grab).await.expect("target grab");
        }
        let mut other = sample("rid-other-kind");
        other.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        });
        repo.insert(&other).await.expect("same id, other kind");
        repo.insert(&sample("rid-untargeted"))
            .await
            .expect("untargeted grab");

        let found: Vec<String> = repo
            .for_target(GrabTargetKind::Movie, 7)
            .await
            .expect("query")
            .into_iter()
            .map(|grab| grab.release_id)
            .collect();
        assert_eq!(
            vec!["rid-new", "rid-mid", "rid-old"],
            found,
            "every status of this target only, newest first",
        );
        assert!(
            repo.for_target(GrabTargetKind::Movie, 8)
                .await
                .expect("query")
                .is_empty(),
            "a target with no grab has none",
        );
    }

    #[tokio::test]
    async fn failing_a_grab_records_the_reason_and_never_rewrites_a_terminal_row() {
        // The `status = 'grabbed'` scoping is the guarantee: a retired torrent
        // keeps being re-offered, so a later re-walk must not overwrite the
        // first reason with its own.
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let created = repo.insert(&sample("rid-fail")).await.expect("insert");

        repo.fail_by_client_handle(created.download_client, "deadbeef", "first reason", 1_000)
            .await
            .expect("fail");
        let failed = repo
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("row present");
        assert_eq!(GrabStatus::Failed, failed.status);
        assert_eq!(Some("first reason".to_owned()), failed.failure_reason);

        repo.fail_by_client_handle(
            created.download_client,
            "deadbeef",
            "a later re-walk",
            1_000,
        )
        .await
        .expect("second fail is a no-op");
        let unchanged = repo
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("row present");
        assert_eq!(
            Some("first reason".to_owned()),
            unchanged.failure_reason,
            "a terminal row keeps the reason it was retired with",
        );
    }

    #[tokio::test]
    async fn failing_a_grab_by_id_serves_a_row_with_no_client_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut handleless = sample("rid-handleless");
        handleless.external_id = None;
        let created = repo.insert(&handleless).await.expect("insert");

        repo.fail_by_id(created.id, "vanished", 1_000)
            .await
            .expect("fail by id");

        let failed = repo
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("row present");
        assert_eq!(GrabStatus::Failed, failed.status);
        assert_eq!(Some("vanished".to_owned()), failed.failure_reason);
    }

    #[tokio::test]
    async fn mark_imported_by_client_handle_flips_every_open_grab_on_the_handle() {
        // Two duplicate grabs 14 minutes apart share one info-hash on the same
        // client (qBittorrent dedups them onto a single torrent). Flipping only the
        // latest stranded the older row open forever; both open rows on that
        // client must settle together.
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut first = sample("rid-old");
        first.external_id = Some("hash-shared".to_owned());
        first.grabbed_at = 100;
        let first = repo.insert(&first).await.expect("first");
        let mut second = sample("rid-new");
        second.external_id = Some("hash-shared".to_owned());
        second.grabbed_at = 200;
        let second = repo.insert(&second).await.expect("second");
        // A third grab on the same handle that already went terminal must stay put.
        let mut done = sample("rid-done");
        done.external_id = Some("hash-shared".to_owned());
        done.grabbed_at = 50;
        done.status = GrabStatus::Failed;
        let done = repo.insert(&done).await.expect("done");

        repo.mark_imported_by_client_handle(1, "hash-shared", 1_000)
            .await
            .expect("mark_imported_by_client_handle");
        assert_eq!(
            GrabStatus::Imported,
            repo.by_id(first.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "the older open grab is flipped too, not stranded",
        );
        assert_eq!(
            GrabStatus::Imported,
            repo.by_id(second.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "the newer open grab is flipped",
        );
        assert_eq!(
            GrabStatus::Failed,
            repo.by_id(done.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "an already-terminal grab on the handle is left untouched",
        );
    }

    #[tokio::test]
    async fn client_handle_operations_never_cross_two_clients_sharing_one_hash() {
        // Two enabled clients of the same kind can each hold the same
        // info-hash for two *separate* physical downloads. The client-scoped
        // by-handle operations must attribute each solely to its own client — a
        // flip, a resolution, and a progress stamp for client 1's grab must leave
        // client 2's grab on the same handle completely untouched.
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut on_one = sample("rid-client-1");
        on_one.download_client = 1;
        on_one.external_id = Some("hash-shared".to_owned());
        let on_one = repo.insert(&on_one).await.expect("client-1 grab");
        let mut on_two = sample("rid-client-2");
        on_two.download_client = 2;
        on_two.external_id = Some("hash-shared".to_owned());
        let on_two = repo.insert(&on_two).await.expect("client-2 grab");

        // Resolution is client-scoped: each client resolves its own grab.
        assert_eq!(
            "rid-client-1",
            repo.by_client_handle(1, "hash-shared")
                .await
                .expect("by_client_handle")
                .expect("some")
                .release_id,
        );
        assert_eq!(
            "rid-client-2",
            repo.by_client_handle(2, "hash-shared")
                .await
                .expect("by_client_handle")
                .expect("some")
                .release_id,
        );

        // A progress stamp for client 1 touches only client 1's grab.
        repo.touch_progress(1, "hash-shared", 777)
            .await
            .expect("touch_progress");
        assert_eq!(
            Some(777),
            repo.by_id(on_one.id)
                .await
                .expect("by_id")
                .expect("some")
                .last_progress_at,
        );
        assert_eq!(
            None,
            repo.by_id(on_two.id)
                .await
                .expect("by_id")
                .expect("some")
                .last_progress_at,
            "client 2's grab is not progressed by client 1's poll",
        );

        // Settling client 1's grab leaves client 2's open and healthy.
        repo.mark_imported_by_client_handle(1, "hash-shared", 1_000)
            .await
            .expect("mark_imported_by_client_handle");
        assert_eq!(
            GrabStatus::Imported,
            repo.by_id(on_one.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
        );
        assert_eq!(
            GrabStatus::Grabbed,
            repo.by_id(on_two.id)
                .await
                .expect("by_id")
                .expect("some")
                .status,
            "client 2's grab stays open when client 1's is imported",
        );
    }

    #[tokio::test]
    async fn has_open_grab_reflects_the_grab_lifecycle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: 5,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: 6,
            },
        )
        .await;
        let repo = storage.grab_history();
        assert!(
            !repo
                .has_open_grab(GrabTargetKind::Series, 5)
                .await
                .expect("has_open_grab"),
            "a target with no grab has no open grab",
        );
        let mut grab = sample("rid-open");
        grab.media_target = Some(GrabTarget {
            kind: GrabTargetKind::Series,
            id: 5,
        });
        let created = repo.insert(&grab).await.expect("insert");
        assert!(
            repo.has_open_grab(GrabTargetKind::Series, 5)
                .await
                .expect("has_open_grab"),
            "a grabbed row is an open grab",
        );
        // A different target is unaffected.
        assert!(
            !repo
                .has_open_grab(GrabTargetKind::Series, 6)
                .await
                .expect("has_open_grab"),
        );
        for terminal in [GrabStatus::Imported, GrabStatus::Failed] {
            repo.mark_status(created.id, terminal, 1_000)
                .await
                .expect("mark_status");
            assert!(
                !repo
                    .has_open_grab(GrabTargetKind::Series, 5)
                    .await
                    .expect("has_open_grab"),
                "a {terminal:?} grab is no longer open",
            );
        }
    }

    #[tokio::test]
    async fn an_open_grab_of_a_release_counts_only_for_its_own_title() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        for kind in [
            GrabTargetKind::Movie,
            GrabTargetKind::Series,
            GrabTargetKind::Album,
        ] {
            let title = GrabTarget { kind, id: 5 };
            let other_title = GrabTarget { kind, id: 6 };
            seed_title(&storage, title).await;
            seed_title(&storage, other_title).await;
            let mut grab = sample("rid-open");
            grab.media_target = Some(title);
            let created = repo.insert(&grab).await.expect("insert");
            let open = |target: GrabTarget, release_id: &'static str| {
                let repo = storage.grab_history();
                async move {
                    repo.has_open_grab_of_release(target, release_id)
                        .await
                        .expect("has_open_grab_of_release")
                }
            };

            assert_eq!(
                [true, false, false],
                [
                    open(title, "rid-open").await,
                    open(other_title, "rid-open").await,
                    open(title, "rid-other").await,
                ],
                "a {kind:?} grab is open for its own release and title, never another title's or \
                 another release's",
            );
            for terminal in [GrabStatus::Imported, GrabStatus::Failed] {
                repo.mark_status(created.id, terminal, 1_000)
                    .await
                    .expect("mark_status");
                assert!(
                    !open(title, "rid-open").await,
                    "a {terminal:?} {kind:?} grab is no longer open",
                );
            }
        }
    }

    #[tokio::test]
    async fn open_grabs_returns_only_grabbed_rows() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let mut open_older = sample("rid-open-old");
        open_older.grabbed_at = 100;
        let open_older = repo.insert(&open_older).await.expect("open older");
        let mut open_newer = sample("rid-open-new");
        open_newer.grabbed_at = 200;
        let open_newer = repo.insert(&open_newer).await.expect("open newer");
        let closed = repo.insert(&sample("rid-closed")).await.expect("closed");
        repo.mark_status(closed.id, GrabStatus::Imported, 1_000)
            .await
            .expect("mark_status");

        let open = repo.open_grabs().await.expect("open_grabs");
        assert_eq!(
            vec![open_newer.id, open_older.id],
            open.iter().map(|g| g.id).collect::<Vec<_>>(),
            "only the two grabbed rows, newest first",
        );
    }

    #[tokio::test]
    async fn retired_handles_reads_the_newest_grab_on_each_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        for grab in [
            grab_on(1, "h-retired", GrabStatus::Failed, 100),
            grab_on(1, "h-regrabbed", GrabStatus::Failed, 100),
            grab_on(1, "h-regrabbed", GrabStatus::Grabbed, 200),
            grab_on(1, "h-imported-later", GrabStatus::Failed, 100),
            grab_on(1, "h-imported-later", GrabStatus::Imported, 200),
            grab_on(1, "h-open", GrabStatus::Grabbed, 100),
        ] {
            repo.insert(&grab).await.expect("insert grab");
        }

        let retired = repo
            .retired_handles(
                1,
                &[
                    "h-retired",
                    "h-regrabbed",
                    "h-imported-later",
                    "h-open",
                    "h-never-grabbed",
                ],
            )
            .await
            .expect("retired_handles");

        assert_eq!(
            HashSet::from(["h-retired".to_owned()]),
            retired,
            "only a handle whose newest grab is `failed` reads retired",
        );
    }

    #[tokio::test]
    async fn retired_video_handles_are_the_retired_handles_whose_newest_grab_names_a_movie_or_series()
     {
        let TestStorage { storage, dir: _dir } = storage().await;
        for target in [
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
            GrabTarget {
                kind: GrabTargetKind::Series,
                id: 7,
            },
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 7,
            },
        ] {
            seed_title(&storage, target).await;
        }
        let repo = storage.grab_history();
        for grab in [
            targeted_grab_on(1, "h-movie", GrabStatus::Failed, (GrabTargetKind::Movie, 7)),
            targeted_grab_on(
                1,
                "h-series",
                GrabStatus::Failed,
                (GrabTargetKind::Series, 7),
            ),
            targeted_grab_on(1, "h-album", GrabStatus::Failed, (GrabTargetKind::Album, 7)),
            targeted_grab_on(
                1,
                "h-imported",
                GrabStatus::Imported,
                (GrabTargetKind::Movie, 7),
            ),
            grab_on(1, "h-untargeted", GrabStatus::Failed, 100),
        ] {
            repo.insert(&grab).await.expect("insert grab");
        }

        let retired = repo
            .retired_video_handles(
                1,
                &[
                    "h-movie",
                    "h-series",
                    "h-album",
                    "h-imported",
                    "h-untargeted",
                ],
            )
            .await
            .expect("retired_video_handles");

        assert_eq!(
            HashSet::from(["h-movie".to_owned(), "h-series".to_owned()]),
            retired,
            "an album's, an untargeted and an imported grab's handles are left out",
        );
    }

    #[tokio::test]
    async fn retired_handles_never_cross_two_clients_sharing_one_handle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        repo.insert(&grab_on(2, "h-shared", GrabStatus::Failed, 100))
            .await
            .expect("client-2 grab");
        repo.insert(&grab_on(1, "h-shared", GrabStatus::Grabbed, 50))
            .await
            .expect("client-1 grab");

        assert!(
            repo.retired_handles(1, &["h-shared"])
                .await
                .expect("client 1")
                .is_empty(),
            "client 2's retirement says nothing about client 1's open grab",
        );
        assert_eq!(
            HashSet::from(["h-shared".to_owned()]),
            repo.retired_handles(2, &["h-shared"])
                .await
                .expect("client 2"),
            "client 2's own retirement reads retired",
        );
    }

    #[tokio::test]
    async fn retired_handles_of_no_handles_touches_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let retired = storage
            .grab_history()
            .retired_handles(1, &[])
            .await
            .expect("retired_handles");
        assert!(retired.is_empty(), "no handles asked, none retired");
    }

    #[cfg(feature = "crypto")]
    #[tokio::test]
    async fn count_open_for_client_counts_only_that_clients_grabbed_rows() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        for grab in [
            grab_on(1, "h-open-a", GrabStatus::Grabbed, 100),
            grab_on(1, "h-open-b", GrabStatus::Grabbed, 101),
            grab_on(1, "h-imported", GrabStatus::Imported, 102),
            grab_on(1, "h-failed", GrabStatus::Failed, 103),
            grab_on(2, "h-other-client", GrabStatus::Grabbed, 104),
        ] {
            repo.insert(&grab).await.expect("insert");
        }
        let mut conn = storage.pool().read().acquire().await.expect("connection");

        let counts = [
            super::count_open_for_client(&mut conn, 1)
                .await
                .expect("client 1"),
            super::count_open_for_client(&mut conn, 2)
                .await
                .expect("client 2"),
            super::count_open_for_client(&mut conn, 3)
                .await
                .expect("client 3"),
        ];

        assert_eq!(
            [2, 1, 0],
            counts,
            "terminal grabs and other clients' grabs are not counted",
        );
    }

    fn targeted_grab_on(
        download_client: i64,
        external_id: &str,
        status: GrabStatus,
        (kind, target_id): (GrabTargetKind, i64),
    ) -> NewGrab {
        NewGrab {
            media_target: Some(GrabTarget {
                kind,
                id: target_id,
            }),
            ..grab_on(download_client, external_id, status, 100)
        }
    }

    async fn judged(
        storage: &Storage,
        album_id: i64,
        matcher_version: i64,
    ) -> Vec<(String, String, bool)> {
        storage
            .grab_history()
            .judged_releases(album_id, MatcherVersion::new(matcher_version))
            .await
            .expect("judged releases")
            .into_iter()
            .map(|judged| {
                (
                    judged.release_id,
                    judged.external_id.unwrap_or_default(),
                    judged.imported,
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn judged_releases_are_the_albums_grabs_a_matcher_this_new_or_newer_stamped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 8,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: 7,
            },
        )
        .await;
        let repo = storage.grab_history();
        let album = (GrabTargetKind::Album, 7);
        for (grab, stamp) in [
            (
                targeted_grab_on(1, "h-imported", GrabStatus::Imported, album),
                Some(2),
            ),
            (
                targeted_grab_on(1, "h-old", GrabStatus::Failed, album),
                Some(1),
            ),
            (
                targeted_grab_on(1, "h-unjudged", GrabStatus::Failed, album),
                None,
            ),
            (
                targeted_grab_on(
                    1,
                    "h-other-album",
                    GrabStatus::Imported,
                    (GrabTargetKind::Album, 8),
                ),
                Some(2),
            ),
            (
                targeted_grab_on(
                    1,
                    "h-movie",
                    GrabStatus::Imported,
                    (GrabTargetKind::Movie, 7),
                ),
                Some(2),
            ),
        ] {
            let external_id = grab.external_id.clone().expect("handle");
            let target_id = grab.media_target.expect("typed grab").id;
            repo.insert(&grab).await.expect("insert");
            if let Some(version) = stamp {
                repo.stamp_matcher_version(
                    1,
                    &external_id,
                    target_id,
                    MatcherVersion::new(version),
                )
                .await
                .expect("stamp");
            }
        }

        assert_eq!(
            (
                vec![(
                    "rid-h-imported-100".to_owned(),
                    "h-imported".to_owned(),
                    true
                )],
                vec![
                    (
                        "rid-h-imported-100".to_owned(),
                        "h-imported".to_owned(),
                        true
                    ),
                    ("rid-h-old-100".to_owned(), "h-old".to_owned(), false),
                ],
            ),
            (judged(&storage, 7, 2).await, judged(&storage, 7, 1).await),
            "only album 7's grabs stamped by the asked matcher or a newer one are judged, each \
             saying whether it imported; another album's, a movie's and an unstamped grab never \
             are",
        );
    }

    #[tokio::test]
    async fn a_matcher_stamp_skips_an_open_grab_another_album_and_another_clients_download() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 7,
            },
        )
        .await;
        seed_title(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: 8,
            },
        )
        .await;
        let repo = storage.grab_history();
        let album = (GrabTargetKind::Album, 7);
        let mut open = targeted_grab_on(1, "h-shared", GrabStatus::Grabbed, album);
        open.release_id = "rid-open".to_owned();
        for grab in [
            targeted_grab_on(1, "h-shared", GrabStatus::Imported, album),
            open,
            targeted_grab_on(
                1,
                "h-shared",
                GrabStatus::Failed,
                (GrabTargetKind::Album, 8),
            ),
            targeted_grab_on(2, "h-shared", GrabStatus::Failed, album),
        ] {
            repo.insert(&grab).await.expect("insert");
        }

        repo.stamp_matcher_version(1, "h-shared", 7, MatcherVersion::new(3))
            .await
            .expect("stamp");

        assert_eq!(
            (
                vec![("rid-h-shared-100".to_owned(), "h-shared".to_owned(), true)],
                Vec::new(),
            ),
            (judged(&storage, 7, 3).await, judged(&storage, 8, 3).await),
            "album 7's terminal grab on client 1's handle is stamped; the open grab on it, \
             album 8's grab on the same download and client 2's grab on the same handle \
             are not",
        );
    }

    #[tokio::test]
    async fn a_verdict_stamped_by_id_marks_that_terminal_grab_alone() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.grab_history();
        let failed = repo
            .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 100))
            .await
            .expect("insert");
        let sibling = repo
            .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 200))
            .await
            .expect("insert");
        let open = repo
            .insert(&grab_on(1, "h-open", GrabStatus::Grabbed, 300))
            .await
            .expect("insert");

        for id in [failed.id, open.id, open.id + 1] {
            repo.stamp_matcher_version_of(id, MatcherVersion::new(3))
                .await
                .expect("stamp");
        }

        let mut stamped = Vec::new();
        for id in [failed.id, sibling.id, open.id] {
            stamped.push(
                sqlx::query_scalar::<_, Option<i64>>(
                    "SELECT matcher_version FROM grab_history WHERE id = ?1",
                )
                .bind(id)
                .fetch_one(storage.pool().read())
                .await
                .expect("the stamp reads"),
            );
        }
        assert_eq!(
            vec![Some(3), None, None],
            stamped,
            "the terminal grab named is stamped; its sibling on the handle, an open grab \
             and an absent id are left as they are",
        );
    }

    const DAY: i64 = 86_400;

    const fn title(kind: GrabTargetKind, id: i64) -> GrabTarget {
        GrabTarget { kind, id }
    }

    async fn open_grab(storage: &Storage, target: GrabTarget, episodes: &[i64]) -> GrabRecord {
        let handle = format!(
            "handle-{}",
            storage.grab_history().list().await.unwrap().len()
        );
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(handle),
                media_target: Some(target),
                ..sample("rid-dead")
            })
            .await
            .expect("insert");
        for episode in episodes {
            sqlx::query(
                "INSERT INTO episode_history (episode_id, kind, release_title, grab_id, created_at)
                 VALUES (?1, 'grabbed', 'Dead', ?2, 1)",
            )
            .bind(episode)
            .bind(grab.id)
            .execute(storage.pool().write())
            .await
            .expect("the coverage writes");
        }
        grab
    }

    async fn dead_post(storage: &Storage, target: GrabTarget, episodes: &[i64], ended: i64) {
        let grab = open_grab(storage, target, episodes).await;
        storage
            .grab_history()
            .fail_asking_for_a_retry(1, grab.external_id.as_deref().unwrap(), "Aborted", ended)
            .await
            .expect("the dead post retires its grab");
    }

    async fn seed_two_episodes(storage: &Storage) {
        seed_title(storage, title(GrabTargetKind::Series, 6)).await;
        for statement in [
            "INSERT INTO seasons (id, series_id, number, monitored) VALUES (60, 6, 1, 1)",
            "INSERT INTO episodes (id, series_id, season_id, number, monitored)
             VALUES (601, 6, 60, 1, 1), (602, 6, 60, 2, 1)",
        ] {
            sqlx::query(statement)
                .execute(storage.pool().write())
                .await
                .expect("the episodes are seeded");
        }
    }

    async fn owed(storage: &Storage, scope: RetryScope, now: i64) -> HashSet<i64> {
        storage
            .grab_history()
            .retries_owed(scope, at(now))
            .await
            .expect("the owed retries read")
    }

    #[tokio::test]
    async fn a_movie_is_owed_a_retry_until_its_next_search_and_only_by_a_grab_that_asked() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie = title(GrabTargetKind::Movie, 7);
        seed_title(&storage, movie).await;
        let scope = RetryScope::Movie(7);
        let stalled = open_grab(&storage, movie, &[]).await;
        storage
            .grab_history()
            .fail_by_client_handle(1, stalled.external_id.as_deref().unwrap(), "stalled", DAY)
            .await
            .expect("a stall asks for nothing");
        let after_a_stall = owed(&storage, scope, DAY + 60).await;
        dead_post(&storage, movie, &[], DAY).await;
        storage
            .movies()
            .mark_searched(7, at(DAY))
            .await
            .expect("the search that grabbed the dead post stamps its second");

        let after_the_dead_post = owed(&storage, scope, DAY + 60).await;
        let a_day_on = owed(&storage, scope, 2 * DAY).await;
        storage
            .movies()
            .mark_searched(7, at(DAY + 120))
            .await
            .expect("the next search stamps the movie");

        assert_eq!(
            [
                HashSet::new(),
                HashSet::from([7]),
                HashSet::new(),
                HashSet::new(),
            ],
            [
                after_a_stall,
                after_the_dead_post,
                a_day_on,
                owed(&storage, scope, DAY + 180).await,
            ],
        );
    }

    #[tokio::test]
    async fn a_dead_post_its_operator_imported_by_hand_asks_for_nothing_more() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album = title(GrabTargetKind::Album, 5);
        seed_title(&storage, album).await;
        let artist: i64 = sqlx::query_scalar("SELECT artist_id FROM albums WHERE id = 5")
            .fetch_one(storage.pool().read())
            .await
            .expect("the album's artist");
        dead_post(&storage, album, &[], DAY).await;
        let before = owed(&storage, RetryScope::Artist(artist), DAY + 60).await;
        let grab = storage
            .grab_history()
            .list()
            .await
            .expect("grabs")
            .remove(0);

        storage
            .grab_history()
            .mark_imported_by_hand(grab.id, DAY + 30)
            .await
            .expect("the hand import settles the grab");

        assert_eq!(
            (HashSet::from([5]), HashSet::new()),
            (
                before,
                owed(&storage, RetryScope::Artist(artist), DAY + 60).await
            ),
        );
    }

    #[tokio::test]
    async fn only_the_episodes_a_dead_post_covered_are_owed_a_retry() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_two_episodes(&storage).await;
        dead_post(&storage, title(GrabTargetKind::Series, 6), &[602], DAY).await;

        assert_eq!(
            (HashSet::from([602]), HashSet::new()),
            (
                owed(&storage, RetryScope::Series(6), DAY + 60).await,
                owed(&storage, RetryScope::Series(7), DAY + 60).await,
            ),
        );
    }

    #[tokio::test]
    async fn the_retries_taken_are_the_days_highest_count_over_the_titles_a_grab_covers() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_two_episodes(&storage).await;
        let series = title(GrabTargetKind::Series, 6);
        let movie = title(GrabTargetKind::Movie, 7);
        let album = title(GrabTargetKind::Album, 5);
        for target in [movie, album] {
            seed_title(&storage, target).await;
        }
        dead_post(&storage, series, &[601], 1).await;
        dead_post(&storage, series, &[601], DAY).await;
        dead_post(&storage, series, &[601, 602], DAY + 10).await;
        dead_post(&storage, movie, &[], DAY).await;
        sqlx::query("INSERT INTO tracks (id, album_id, disc_number, track_number, title) VALUES (50, 5, 1, 1, 'Song')")
            .execute(storage.pool().write())
            .await
            .expect("the track is seeded");
        let item = open_grab(&storage, album, &[]).await;
        sqlx::query("INSERT INTO grab_tracks (grab_id, track_id, file) VALUES (?1, 50, '01.flac')")
            .bind(item.id)
            .execute(storage.pool().write())
            .await
            .expect("the item grab's coverage writes");
        let untargeted = storage
            .grab_history()
            .insert(&sample("rid-untargeted"))
            .await
            .expect("insert");
        let mut taken = Vec::new();

        for grab in [
            open_grab(&storage, series, &[601, 602]).await,
            open_grab(&storage, series, &[602]).await,
            open_grab(&storage, series, &[]).await,
            open_grab(&storage, movie, &[]).await,
            open_grab(&storage, album, &[]).await,
            item,
            untargeted,
        ] {
            taken.push(
                storage
                    .grab_history()
                    .retries_taken(&grab, at(DAY + 60))
                    .await
                    .expect("the retries taken read"),
            );
        }

        assert_eq!(
            vec![Some(2), Some(1), None, Some(1), Some(0), None, None],
            taken,
            "a pack of both episodes, one episode, a pack that recorded none, the movie, \
             the album, one track of it and a grab made for no title",
        );
    }

    fn grab_on(
        download_client: i64,
        external_id: &str,
        status: GrabStatus,
        grabbed_at: i64,
    ) -> NewGrab {
        NewGrab {
            download_client,
            external_id: Some(external_id.to_owned()),
            status,
            grabbed_at,
            ..sample(&format!("rid-{external_id}-{grabbed_at}"))
        }
    }
}
