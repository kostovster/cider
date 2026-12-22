//! Episode-history persistence — the per-episode audit trail.
//!
//! A history row's `episode_id` is `ON
//! DELETE CASCADE`, so an episode's trail is removed with the episode.

use std::collections::HashMap;

use cider_core::{EpisodeHistory, EpisodeHistoryKind, QualityTier};
use jiff::Timestamp;
use sqlx::{Executor, QueryBuilder, Sqlite};

use super::convert::{datetime_to_unix, str_to_quality_opt, unix_to_datetime};
use super::failure_backoff::{ConsecutiveFailures, EPISODE_STREAK_ENDS};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

/// The `release_title` cleanup gives each `deleted` row it writes for an
/// episode whose file it removed after the episode was watched.
pub const REMOVED_AFTER_WATCHING: &str = "removed after watching";

/// The removal of an episode's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeRemoval {
    /// When the file was removed.
    pub at: Timestamp,
    /// The removed file's quality tier, when it was known.
    pub quality: Option<QualityTier>,
    /// Whether cleanup removed it after the episode was watched, by its own note
    /// ([`REMOVED_AFTER_WATCHING`]) alone.
    pub after_watching: bool,
}

/// Input to [`EpisodeHistoryRepo::record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodeHistory {
    /// Owning episode.
    pub episode_id: i64,
    /// What happened.
    pub kind: EpisodeHistoryKind,
    /// The release title involved, when relevant.
    pub release_title: Option<String>,
    /// The quality tier involved, when relevant.
    pub quality: Option<QualityTier>,
    /// Error message, when the event is a failure.
    pub error: Option<String>,
    /// The `grab_history` row this event originated from, when known — set on a
    /// `grabbed` row so the derived "still waiting on a live grab" read can join
    /// through to the grab's own lifecycle status. `None` for events with no
    /// originating grab (imports without a recorded grab, deletions, and legacy
    /// rows the migration backfill could not resolve).
    pub grab_id: Option<i64>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// One monitored-scope episode's open-grab download handle (returned by
/// [`EpisodeHistoryRepo::open_grab_coverage_for_series`]).
///
/// An episode whose grab has gone terminal (`imported`/`failed`), or
/// which has no linked open grab, is not returned.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EpisodeGrabCoverage {
    /// The episode an open grab covers.
    pub episode_id: i64,
    /// Client-side handle id (qBittorrent info-hash) of the covering open grab to
    /// intersect with the in-flight queue, or `None` when the client reported
    /// none.
    pub external_id: Option<String>,
}

/// An episode failure to record once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeFailure<'a> {
    /// Release `release_title` failed for `reason`, keyed by the release and
    /// the stored error.
    Release {
        release_title: &'a str,
        reason: &'a str,
        grab_id: Option<i64>,
    },
    /// An import of `source` found another file at `destination`, keyed by the
    /// stored error alone, so another download conflicting there is no new
    /// failure.
    ImportConflict {
        source: &'a str,
        destination: &'a str,
    },
}

// The raw `episode_history` row — `kind` still the contract string.
struct EpisodeHistoryRow {
    id: i64,
    episode_id: i64,
    kind: String,
    release_title: Option<String>,
    quality: Option<String>,
    error: Option<String>,
    created_at: i64,
}

/// Persistence for the `episode_history` table.
pub struct EpisodeHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> EpisodeHistoryRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Record a history row and return the stored record.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `episode_id`
    /// violates the FK).
    pub async fn record(
        &self,
        history: &NewEpisodeHistory,
    ) -> Result<EpisodeHistory, StorageError> {
        record_with(self.pool.write(), history).await
    }

    /// Record `failure` as a `Failed` row on `episode_id` unless the episode's
    /// newest row already is that failure; true when a row was written.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_failed_once(
        &self,
        episode_id: i64,
        failure: EpisodeFailure<'_>,
        created_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let (release_title, error, grab_id, keyed_on_release) = match failure {
            EpisodeFailure::Release {
                release_title,
                reason,
                grab_id,
            } => (
                release_title,
                redact::sanitize_failure_reason(reason),
                grab_id,
                true,
            ),
            EpisodeFailure::ImportConflict {
                source,
                destination,
            } => (
                source,
                redact::sanitize_failure_reason(&super::import_conflict_note(destination)),
                None,
                false,
            ),
        };
        let failed = EpisodeHistoryKind::Failed.as_str();
        let created_at = datetime_to_unix(created_at);
        let written = sqlx::query!(
            r#"INSERT INTO episode_history
                   (episode_id, kind, release_title, quality, error, grab_id, created_at)
                   SELECT ?1, ?2, ?3, NULL, ?4, ?5, ?6
                    WHERE NOT COALESCE((SELECT h.kind = ?2
                                               AND (NOT ?7 OR h.release_title IS ?3)
                                               AND h.error IS ?4
                                          FROM episode_history h
                                         WHERE h.episode_id = ?1
                                         ORDER BY h.created_at DESC, h.id DESC
                                         LIMIT 1), 0)"#,
            episode_id,
            failed,
            release_title,
            error,
            grab_id,
            created_at,
            keyed_on_release,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    /// List `episode_id`'s history, newest first then by id. Served by the
    /// `(episode_id, created_at)` index.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_episode(&self, episode_id: i64) -> Result<Vec<EpisodeHistory>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   episode_id AS "episode_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   quality AS "quality?: String",
                   error AS "error?: String",
                   created_at AS "created_at!: i64"
               FROM episode_history
               WHERE episode_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            episode_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// List every history row of series `series_id`'s episodes, newest first
    /// then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_series(&self, series_id: i64) -> Result<Vec<EpisodeHistory>, StorageError> {
        let rows = sqlx::query_as!(
            EpisodeHistoryRow,
            r#"SELECT
                   episode_history.id AS "id!: i64",
                   episode_history.episode_id AS "episode_id!: i64",
                   episode_history.kind AS "kind!: String",
                   episode_history.release_title AS "release_title?: String",
                   episode_history.quality AS "quality?: String",
                   episode_history.error AS "error?: String",
                   episode_history.created_at AS "created_at!: i64"
               FROM episode_history
               JOIN episodes ON episodes.id = episode_history.episode_id
               WHERE episodes.series_id = ?1
               ORDER BY episode_history.created_at DESC, episode_history.id DESC"#,
            series_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The newest removal of a file of each of `episode_ids`, for the episodes not
    /// imported again since; an episode with none has no entry.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a stored time out of range or a
    /// stored quality that names no tier, or [`StorageError::Query`] on a
    /// query failure.
    pub async fn last_removals(
        &self,
        episode_ids: &[i64],
    ) -> Result<HashMap<i64, EpisodeRemoval>, StorageError> {
        if episode_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut builder = QueryBuilder::<Sqlite>::new(
            "SELECT h.episode_id AS episode_id, h.created_at AS created_at, \
                 h.quality AS quality, h.release_title IS ",
        );
        builder.push_bind(REMOVED_AFTER_WATCHING);
        builder.push(
            " AS after_watching \
             FROM episode_history h \
             WHERE h.kind = ",
        );
        builder.push_bind(EpisodeHistoryKind::Deleted.as_str());
        builder.push(
            " AND h.created_at > COALESCE((SELECT MAX(i.created_at) FROM episode_history i \
                 WHERE i.episode_id = h.episode_id AND i.kind IN (",
        );
        builder.push_bind(EpisodeHistoryKind::Imported.as_str());
        builder.push(", ");
        builder.push_bind(EpisodeHistoryKind::Upgraded.as_str());
        builder.push(")), ");
        builder.push_bind(i64::MIN);
        builder.push(") AND h.episode_id IN (");
        let mut separated = builder.separated(", ");
        for id in episode_ids {
            separated.push_bind(*id);
        }
        builder.push(") ORDER BY h.created_at, h.id");
        let rows = builder
            .build_query_as::<(i64, i64, Option<String>, bool)>()
            .fetch_all(self.pool.read())
            .await?;
        // Rows come oldest first, so each episode keeps its newest removal.
        rows.into_iter()
            .map(|(episode_id, created_at, quality, after_watching)| {
                Ok((
                    episode_id,
                    EpisodeRemoval {
                        at: unix_to_datetime(created_at, "episode_history.created_at")?,
                        quality: str_to_quality_opt(quality, "episode_history")?,
                        after_watching,
                    },
                ))
            })
            .collect()
    }

    /// The episode ids under `series_id` whose `Grabbed` history row is still
    /// backed by an *open* grab — one whose `grab_history.status` is `grabbed`.
    /// This is the persisted no-double-grab gate: an episode with a live grab is
    /// not re-grabbed, but one whose grab has since failed or imported (or whose
    /// `grabbed` row has no linked grab at all) re-opens for search.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn open_grabbed_episode_ids(&self, series_id: i64) -> Result<Vec<i64>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let rows = sqlx::query!(
            r#"SELECT DISTINCT eh.episode_id AS "episode_id!: i64"
               FROM episode_history eh
               JOIN episodes e ON e.id = eh.episode_id
               JOIN grab_history gh ON gh.id = eh.grab_id
               WHERE e.series_id = ?1 AND eh.kind = ?2 AND gh.status = 'grabbed'"#,
            series_id,
            kind,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows.into_iter().map(|row| row.episode_id).collect())
    }

    /// The open-grab download handle per covered episode across `series_id`
    /// (returned as [`EpisodeGrabCoverage`]): each episode whose `Grabbed` history
    /// row links to an open (`grabbed`) grab, paired with that grab's
    /// `external_id`. An episode
    /// whose grab has gone terminal, or which has no open linked grab, is omitted.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn open_grab_coverage_for_series(
        &self,
        series_id: i64,
    ) -> Result<Vec<EpisodeGrabCoverage>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let rows = sqlx::query!(
            r#"SELECT DISTINCT
                   eh.episode_id AS "episode_id!: i64",
                   gh.external_id AS "external_id?: String"
               FROM episode_history eh
               JOIN episodes e ON e.id = eh.episode_id
               JOIN grab_history gh ON gh.id = eh.grab_id
               WHERE e.series_id = ?1 AND eh.kind = ?2 AND gh.status = 'grabbed'
               ORDER BY eh.episode_id"#,
            series_id,
            kind,
        )
        .fetch_all(self.pool.read())
        .await?;
        Ok(rows
            .into_iter()
            .map(|row| EpisodeGrabCoverage {
                episode_id: row.episode_id,
                external_id: row.external_id,
            })
            .collect())
    }

    /// The id of the grab that landed the newest file for `episode_id` — its
    /// most recent `Grabbed` history row whose linked grab reached `imported`.
    ///
    /// Two limits the caller should know. The grain is the EPISODE, not the
    /// file: an episode backing more than one file resolves the newest landed
    /// grab for either, which only a file's own link tells apart. And on a row
    /// older than migration 0056, `grab_id` was backfilled by matching an
    /// identical release title within the same series, so such a row is a
    /// strong correlation rather than a proven origin.
    ///
    /// `None` when the episode has no such row: a manually imported file, or a
    /// grab predating the `grab_id` link.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn latest_imported_grab_for_episode(
        &self,
        episode_id: i64,
    ) -> Result<Option<i64>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        // Through the episode's own `Grabbed` row: a TV grab targets the series,
        // whose newest imported grab is rarely the one that landed this episode.
        let row = sqlx::query!(
            r#"SELECT gh.id AS "grab_id!: i64"
               FROM episode_history eh
               JOIN grab_history gh ON gh.id = eh.grab_id
               WHERE eh.episode_id = ?1 AND eh.kind = ?2 AND gh.status = 'imported'
               ORDER BY eh.created_at DESC, eh.id DESC
               LIMIT 1"#,
            episode_id,
            kind,
        )
        .fetch_optional(self.pool.read())
        .await?;
        Ok(row.map(|row| row.grab_id))
    }

    /// The episode ids whose `Grabbed` history row links to `grab_id` — exactly
    /// the episodes THIS grab covered.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn episode_ids_for_grab(&self, grab_id: i64) -> Result<Vec<i64>, StorageError> {
        let kind = EpisodeHistoryKind::Grabbed.as_str();
        let mut builder =
            QueryBuilder::new("SELECT DISTINCT episode_id FROM episode_history WHERE grab_id = ");
        builder.push_bind(grab_id);
        builder.push(" AND kind = ");
        builder.push_bind(kind);
        builder
            .build_query_scalar::<i64>()
            .fetch_all(self.pool.read())
            .await
            .map_err(StorageError::from)
    }

    /// The episode's consecutive import/grab failures: the `Failed` rows recorded
    /// after its newest `Imported` or `Upgraded` row (all of them when it has
    /// neither), with the newest failure's time; [`ConsecutiveFailures::none`]
    /// when there is none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a timestamp decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn consecutive_failures(
        &self,
        episode_id: i64,
    ) -> Result<ConsecutiveFailures, StorageError> {
        let failed = EpisodeHistoryKind::Failed.as_str();
        let [imported, upgraded] = EPISODE_STREAK_ENDS.map(EpisodeHistoryKind::as_str);
        let floor = i64::MIN;
        let row = sqlx::query!(
            r#"SELECT
                   COUNT(*) AS "count!: u32",
                   MAX(created_at) AS "last_failed_at?: i64"
               FROM episode_history
               WHERE episode_id = ?1
                 AND kind = ?2
                 AND created_at > COALESCE(
                     (SELECT MAX(created_at) FROM episode_history
                      WHERE episode_id = ?1 AND kind IN (?3, ?5)),
                     ?4)"#,
            episode_id,
            failed,
            imported,
            floor,
            upgraded,
        )
        .fetch_one(self.pool.read())
        .await?;
        ConsecutiveFailures::from_stored(row.count, row.last_failed_at)
    }

    fn decode_row(row: EpisodeHistoryRow) -> Result<EpisodeHistory, StorageError> {
        let kind = EpisodeHistoryKind::parse(&row.kind).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown episode_history kind {:?}", row.kind))
        })?;
        Ok(EpisodeHistory {
            id: row.id,
            episode_id: row.episode_id,
            kind,
            release_title: row.release_title,
            quality: str_to_quality_opt(row.quality, "episode_history")?,
            error: row.error,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

/// [`EpisodeHistoryRepo::record`] on a caller-supplied executor — the same
/// `error` sanitising and the same stored row — so a unit of work in a sibling
/// repo can record history inside its own transaction.
///
/// # Errors
/// As [`EpisodeHistoryRepo::record`].
pub(super) async fn record_with<'executor, E>(
    executor: E,
    history: &NewEpisodeHistory,
) -> Result<EpisodeHistory, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let kind = history.kind.as_str();
    // The `error` column exists only for a failure, and a failure's prose
    // quotes the download client's own error — which on a private tracker
    // quotes the announce URL back. Sanitised unconditionally here (the
    // redact module's [`crate::ClientReportedError`] fold); idempotent, so a
    // reason that already went through the type is unchanged.
    let error = history
        .error
        .as_deref()
        .map(redact::sanitize_failure_reason);
    let created_at = datetime_to_unix(history.created_at);
    let quality = history.quality.map(QualityTier::as_str);
    let row = sqlx::query_as!(
        EpisodeHistoryRow,
        r#"INSERT INTO episode_history
                   (episode_id, kind, release_title, quality, error, grab_id, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
               RETURNING
                   id AS "id!: i64",
                   episode_id AS "episode_id!: i64",
                   kind,
                   release_title AS "release_title?: String",
                   quality AS "quality?: String",
                   error AS "error?: String",
                   created_at AS "created_at!: i64""#,
        history.episode_id,
        kind,
        history.release_title,
        quality,
        error,
        history.grab_id,
        created_at,
    )
    .fetch_one(executor)
    .await?;
    EpisodeHistoryRepo::decode_row(row)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{
        ConsecutiveFailures, EpisodeFailure, EpisodeGrabCoverage, EpisodeHistoryRepo,
        NewEpisodeHistory,
    };
    use crate::repo::episode::NewEpisode;
    use crate::repo::grab_history::{GrabTarget, GrabbedBy, NewGrab};
    use crate::repo::quality_profile::NewQualityProfile;
    use crate::repo::root_folder::NewRootFolder;
    use crate::repo::season::NewSeason;
    use crate::repo::series::NewSeries;
    use crate::storage::Storage;
    use crate::test_util::{TestStorage, at, storage};
    use cider_core::{
        EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile,
        QualityTier, Series, SeriesStatus, TvdbId,
    };
    use std::collections::{BTreeSet, HashMap};

    async fn episode(storage: &Storage) -> i64 {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Test".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(1_u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Series".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let ep = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("episode");
        ep.id
    }

    #[tokio::test]
    async fn the_newest_removal_since_the_last_import_says_whether_it_was_watched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = episode(&storage).await;
        let repo = storage.episode_history();
        let record = |kind, release_title: Option<&str>, created_at| NewEpisodeHistory {
            episode_id: id,
            kind,
            release_title: release_title.map(str::to_owned),
            quality: Some(QualityTier::WebDl1080p),
            error: None,
            grab_id: None,
            created_at: at(created_at),
        };
        let read = || async { repo.last_removals(&[id]).await.expect("read") };
        let removal = |secs, after_watching| {
            HashMap::from([(
                id,
                super::EpisodeRemoval {
                    at: at(secs),
                    quality: Some(QualityTier::WebDl1080p),
                    after_watching,
                },
            )])
        };

        repo.record(&record(EpisodeHistoryKind::Deleted, None, 100))
            .await
            .expect("operator delete");
        let after_operator = read().await;
        repo.record(&record(
            EpisodeHistoryKind::Deleted,
            Some(super::REMOVED_AFTER_WATCHING),
            200,
        ))
        .await
        .expect("cleanup delete");
        let after_cleanup = read().await;
        repo.record(&record(
            EpisodeHistoryKind::Imported,
            Some("Show.S01E01"),
            300,
        ))
        .await
        .expect("import");
        let after_import = read().await;

        assert_eq!(
            (
                removal(100, false),
                removal(200, true),
                HashMap::new(),
                HashMap::new(),
            ),
            (
                after_operator,
                after_cleanup,
                after_import,
                repo.last_removals(&[]).await.expect("none"),
            ),
            "only cleanup's own note says the episode was watched, and an import ends it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn record_round_trips_each_kind() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        for (idx, kind) in EpisodeHistoryKind::ALL.into_iter().enumerate() {
            let created_at = at(100 + i64::try_from(idx).expect("small index"));
            let created = repo
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind,
                    release_title: Some(format!("release {kind}")),
                    quality: Some(QualityTier::WebDl1080p),
                    error: None,
                    grab_id: None,
                    created_at,
                })
                .await
                .expect("record");
            assert_eq!(kind, created.kind);
        }
        let listed = repo.by_episode(episode_id).await.expect("by_episode");
        assert_eq!(EpisodeHistoryKind::ALL.len(), listed.len());
    }

    #[tokio::test]
    async fn record_carries_error_for_a_failure() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        let created = repo
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Failed,
                release_title: Some("bad.release".to_owned()),
                quality: None,
                error: Some("hardlink failed".to_owned()),
                grab_id: None,
                created_at: at(100),
            })
            .await
            .expect("record");
        assert_eq!(Some("hardlink failed".to_owned()), created.error);
        assert_eq!(None, created.quality);
    }

    #[tokio::test]
    async fn by_episode_orders_newest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        let older = repo
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(100),
            })
            .await
            .expect("older");
        let newer = repo
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Imported,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(200),
            })
            .await
            .expect("newer");
        let listed = repo.by_episode(episode_id).await.expect("by_episode");
        assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
    }

    async fn episode_of_another_series(storage: &Storage, series: &Series) -> i64 {
        let other_series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(2_u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Other".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2010),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: series.quality_profile_id,
                root_folder_id: series.root_folder_id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("other series");
        let other_season = storage
            .seasons()
            .create(&NewSeason {
                series_id: other_series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("other season");
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: other_series.id,
                season_id: other_season.id,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("other series' episode")
            .id
    }

    #[tokio::test]
    async fn by_series_lists_its_episodes_rows_newest_first_and_no_other_series() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let first = episode(&storage).await;
        let first_row = storage
            .episodes()
            .by_id(first)
            .await
            .expect("by_id")
            .expect("episode");
        let series = storage
            .series()
            .by_id(first_row.series_id)
            .await
            .expect("by_id")
            .expect("series");
        let second = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: first_row.season_id,
                number: 2,
                absolute_number: Some(2),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second episode")
            .id;
        let elsewhere = episode_of_another_series(&storage, &series).await;
        let repo = storage.episode_history();
        let record = |episode_id, created_at| {
            let repo = &repo;
            async move {
                repo.record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: None,
                    created_at: at(created_at),
                })
                .await
                .expect("history row")
                .id
            }
        };
        let oldest = record(first, 100).await;
        let tied_earlier_id = record(second, 200).await;
        let tied_later_id = record(first, 200).await;
        record(elsewhere, 300).await;

        assert_eq!(
            vec![tied_later_id, tied_earlier_id, oldest],
            repo.by_series(series.id)
                .await
                .expect("by_series")
                .into_iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            "every episode's rows of the series, newest first then by id, none of another series",
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    struct StoredFailure {
        release_title: Option<String>,
        error: Option<String>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Recorded {
        written: Vec<bool>,
        oldest_first: Vec<StoredFailure>,
    }

    async fn record_each(
        storage: &Storage,
        episode_id: i64,
        failures: &[EpisodeFailure<'_>],
    ) -> Recorded {
        let repo = storage.episode_history();
        let mut written = Vec::new();
        for (secs, failure) in (100..).step_by(100).zip(failures) {
            written.push(
                repo.record_failed_once(episode_id, *failure, at(secs))
                    .await
                    .expect("the failure is judged"),
            );
        }
        let mut oldest_first: Vec<_> = repo
            .by_episode(episode_id)
            .await
            .expect("the history reads")
            .into_iter()
            .map(|row| StoredFailure {
                release_title: row.release_title,
                error: row.error,
            })
            .collect();
        oldest_first.reverse();
        Recorded {
            written,
            oldest_first,
        }
    }

    fn release(release_title: &str) -> EpisodeFailure<'_> {
        EpisodeFailure::Release {
            release_title,
            reason: "stalled",
            grab_id: None,
        }
    }

    fn conflict(source: &str) -> EpisodeFailure<'_> {
        EpisodeFailure::ImportConflict {
            source,
            destination: "/tv/Show/Season 1/Show  - S01E01.mkv",
        }
    }

    #[tokio::test]
    async fn a_failure_recorded_again_writes_no_second_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;

        let recorded = record_each(
            &storage,
            episode_id,
            &[
                release("Show.S01E01"),
                release("Show.S01E01"),
                conflict("/dl/a.mkv"),
                conflict("/dl/a.mkv"),
            ],
        )
        .await;

        assert_eq!(
            Recorded {
                written: vec![true, false, true, false],
                oldest_first: vec![
                    StoredFailure {
                        release_title: Some("Show.S01E01".to_owned()),
                        error: Some("stalled".to_owned()),
                    },
                    StoredFailure {
                        release_title: Some("/dl/a.mkv".to_owned()),
                        error: Some(
                            "import conflict: /tv/Show/Season 1/Show - S01E01.mkv already exists"
                                .to_owned()
                        ),
                    },
                ],
            },
            recorded,
            "a failure the newest row already is, its folded error included, writes nothing",
        );
    }

    #[tokio::test]
    async fn a_conflict_of_another_download_at_the_same_destination_writes_no_second_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;

        let recorded = record_each(
            &storage,
            episode_id,
            &[conflict("/dl/a.mkv"), conflict("/dl/b.mkv")],
        )
        .await;

        assert_eq!(
            (vec![true, false], 1),
            (recorded.written, recorded.oldest_first.len()),
            "a conflict keys on its destination alone, never the download's path",
        );
    }

    #[tokio::test]
    async fn a_failure_lands_again_after_a_newer_row_of_another_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;

        let recorded = record_each(
            &storage,
            episode_id,
            &[
                release("Show.S01E01.A"),
                release("Show.S01E01.B"),
                release("Show.S01E01.A"),
            ],
        )
        .await;

        assert_eq!(
            (vec![true, true, true], 3),
            (recorded.written, recorded.oldest_first.len()),
            "only the newest row decides, so another release's failure in between lets the \
             first land again",
        );
    }

    #[tokio::test]
    async fn by_episode_empty_when_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let listed = storage
            .episode_history()
            .by_episode(episode_id)
            .await
            .expect("by_episode");
        assert!(listed.is_empty());
    }

    async fn grab_for(
        storage: &Storage,
        release_id: &str,
        series_id: i64,
        status: GrabStatus,
    ) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id.to_owned(),
                title: format!("{release_id} title"),
                indexer: None,
                download_client: 1,
                external_id: Some(release_id.to_owned()),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: series_id,
                }),
                by: GrabbedBy::Cider,
                status,
                grabbed_at: 100,
            })
            .await
            .expect("grab")
            .id
    }

    #[tokio::test]
    async fn open_grabbed_episode_ids_returns_only_episodes_with_a_live_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let live_ep = episode(&storage).await;
        let series_id = storage
            .episodes()
            .by_id(live_ep)
            .await
            .expect("by_id")
            .expect("episode")
            .series_id;
        let season_id = storage
            .episodes()
            .by_id(live_ep)
            .await
            .expect("by_id")
            .expect("episode")
            .season_id;
        let new_episode = |number: u16| NewEpisode {
            series_id,
            season_id,
            number,
            absolute_number: Some(number),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        };
        let failed_ep = storage
            .episodes()
            .create(&new_episode(2))
            .await
            .expect("failed episode")
            .id;
        let unlinked_ep = storage
            .episodes()
            .create(&new_episode(3))
            .await
            .expect("unlinked episode")
            .id;

        let live_grab = grab_for(&storage, "rid-live", series_id, GrabStatus::Grabbed).await;
        let failed_grab = grab_for(&storage, "rid-failed", series_id, GrabStatus::Failed).await;
        let repo = storage.episode_history();
        // A live grab keeps its episode frozen.
        repo.record(&NewEpisodeHistory {
            episode_id: live_ep,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(live_grab),
            created_at: at(100),
        })
        .await
        .expect("live grabbed row");
        // A grab that has since failed re-opens its episode.
        repo.record(&NewEpisodeHistory {
            episode_id: failed_ep,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(failed_grab),
            created_at: at(101),
        })
        .await
        .expect("failed grabbed row");
        // A legacy grabbed row with no linked grab also re-opens.
        repo.record(&NewEpisodeHistory {
            episode_id: unlinked_ep,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(102),
        })
        .await
        .expect("unlinked grabbed row");

        let open = repo
            .open_grabbed_episode_ids(series_id)
            .await
            .expect("open_grabbed_episode_ids");
        assert_eq!(
            vec![live_ep],
            open,
            "only the episode whose grab is still open is returned",
        );
    }

    #[tokio::test]
    async fn open_grab_coverage_carries_each_covered_episodes_handle() {
        // The `downloading` rollup needs the open grab's handle per covered
        // episode: an episode under a live grab is covered (with its external_id);
        // one under a terminal grab, or with no grab, is not.
        let TestStorage { storage, dir: _dir } = storage().await;
        let live_ep = episode(&storage).await;
        let series_id = storage
            .episodes()
            .by_id(live_ep)
            .await
            .expect("by_id")
            .expect("episode")
            .series_id;
        let season_id = storage
            .episodes()
            .by_id(live_ep)
            .await
            .expect("by_id")
            .expect("episode")
            .season_id;
        let new_episode = |number: u16| NewEpisode {
            series_id,
            season_id,
            number,
            absolute_number: Some(number),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        };
        let terminal_ep = storage
            .episodes()
            .create(&new_episode(2))
            .await
            .expect("terminal episode")
            .id;

        let live_grab = grab_for(&storage, "rid-live", series_id, GrabStatus::Grabbed).await;
        let failed_grab = grab_for(&storage, "rid-failed", series_id, GrabStatus::Failed).await;
        let repo = storage.episode_history();
        repo.record(&NewEpisodeHistory {
            episode_id: live_ep,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(live_grab),
            created_at: at(100),
        })
        .await
        .expect("live grabbed row");
        repo.record(&NewEpisodeHistory {
            episode_id: terminal_ep,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(failed_grab),
            created_at: at(101),
        })
        .await
        .expect("terminal grabbed row");

        let coverage = repo
            .open_grab_coverage_for_series(series_id)
            .await
            .expect("open grab coverage");
        assert_eq!(
            vec![EpisodeGrabCoverage {
                episode_id: live_ep,
                external_id: Some("rid-live".to_owned()),
            }],
            coverage,
            "only the episode under a live grab is covered, with the grab's handle",
        );
    }

    #[tokio::test]
    async fn latest_imported_grab_for_episode_narrows_to_landed_grabs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let series_id = storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("by_id")
            .expect("episode")
            .series_id;
        let repo = storage.episode_history();

        assert_eq!(
            None,
            repo.latest_imported_grab_for_episode(episode_id)
                .await
                .expect("query"),
            "an episode with no history resolves nothing",
        );

        // A still-open grab is not a landed release.
        let open = grab_for(&storage, "rid-open", series_id, GrabStatus::Grabbed).await;
        record_grabbed(&repo, episode_id, open, 1_000).await;
        assert_eq!(
            None,
            repo.latest_imported_grab_for_episode(episode_id)
                .await
                .expect("query"),
            "only an imported grab counts as landed",
        );

        let older = grab_for(&storage, "rid-older", series_id, GrabStatus::Imported).await;
        record_grabbed(&repo, episode_id, older, 2_000).await;
        let newer = grab_for(&storage, "rid-newer", series_id, GrabStatus::Imported).await;
        record_grabbed(&repo, episode_id, newer, 3_000).await;

        assert_eq!(
            Some(newer),
            repo.latest_imported_grab_for_episode(episode_id)
                .await
                .expect("query"),
            "the most recent landed grab wins",
        );
    }

    async fn record_grabbed(
        repo: &EpisodeHistoryRepo<'_>,
        episode_id: i64,
        grab_id: i64,
        created_at: i64,
    ) {
        repo.record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab_id),
            created_at: at(created_at),
        })
        .await
        .expect("history");
    }

    #[tokio::test]
    async fn episode_ids_for_grab_returns_only_this_grabs_episodes() {
        // Two concurrently-open grabs on the same series, each covering a
        // distinct episode. Failing one grab must resolve only its own covered
        // episodes, never the other grab's — the fix for the series-wide overlap.
        let TestStorage { storage, dir: _dir } = storage().await;
        let ep_a = episode(&storage).await;
        let series_id = storage
            .episodes()
            .by_id(ep_a)
            .await
            .expect("by_id")
            .expect("episode")
            .series_id;
        let season_id = storage
            .episodes()
            .by_id(ep_a)
            .await
            .expect("by_id")
            .expect("episode")
            .season_id;
        let ep_b = storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id,
                number: 2,
                absolute_number: Some(2),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second episode")
            .id;

        let grab_a = grab_for(&storage, "rid-a", series_id, GrabStatus::Grabbed).await;
        let grab_b = grab_for(&storage, "rid-b", series_id, GrabStatus::Grabbed).await;
        let repo = storage.episode_history();
        repo.record(&NewEpisodeHistory {
            episode_id: ep_a,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab_a),
            created_at: at(100),
        })
        .await
        .expect("grab-a grabbed row");
        repo.record(&NewEpisodeHistory {
            episode_id: ep_b,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab_b),
            created_at: at(101),
        })
        .await
        .expect("grab-b grabbed row");

        let covered = repo
            .episode_ids_for_grab(grab_a)
            .await
            .expect("episode_ids_for_grab");
        assert_eq!(
            vec![ep_a],
            covered,
            "only the episode grab A covered is returned, never grab B's",
        );
    }

    #[tokio::test]
    async fn episode_ids_for_grab_empty_when_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let covered = storage
            .episode_history()
            .episode_ids_for_grab(9_999)
            .await
            .expect("episode_ids_for_grab");
        assert!(covered.is_empty());
    }

    // Tests `GrabHistoryRepo::for_episode` here, beside the series, episode and history fixtures it needs: the read follows `episode_history.grab_id`.
    #[tokio::test]
    async fn an_episodes_grabs_are_each_covering_grab_newest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let episode = storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("by_id")
            .expect("episode");
        let other_episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: episode.series_id,
                season_id: episode.season_id,
                number: 2,
                absolute_number: Some(2),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second episode")
            .id;
        let older = grab_for(&storage, "rid-older", episode.series_id, GrabStatus::Failed).await;
        let newer = grab_for(
            &storage,
            "rid-newer",
            episode.series_id,
            GrabStatus::Grabbed,
        )
        .await;
        let elsewhere = grab_for(
            &storage,
            "rid-elsewhere",
            episode.series_id,
            GrabStatus::Failed,
        )
        .await;
        let repo = storage.episode_history();
        record_grabbed(&repo, episode_id, older, 100).await;
        record_grabbed(&repo, episode_id, newer, 200).await;
        record_grabbed(&repo, other_episode, elsewhere, 300).await;
        repo.record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Failed,
            release_title: None,
            quality: None,
            error: Some("stalled".to_owned()),
            grab_id: Some(older),
            created_at: at(150),
        })
        .await
        .expect("failed row on the older grab");

        let grabs = storage.grab_history();
        assert_eq!(
            vec![newer, older],
            grabs
                .for_episode(episode_id)
                .await
                .expect("for_episode")
                .into_iter()
                .map(|grab| grab.id)
                .collect::<Vec<_>>(),
            "each covering grab once, newest first, never another episode's grab",
        );
        assert!(
            grabs
                .for_episode(9_999)
                .await
                .expect("for_episode")
                .is_empty(),
            "an episode with no history has no grabs",
        );
    }

    #[tokio::test]
    async fn open_grabbed_episode_ids_empty_when_none() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let series_id = storage
            .episodes()
            .by_id(episode_id)
            .await
            .expect("by_id")
            .expect("episode")
            .series_id;
        let open = storage
            .episode_history()
            .open_grabbed_episode_ids(series_id)
            .await
            .expect("open_grabbed_episode_ids");
        assert!(open.is_empty());
    }

    #[tokio::test]
    async fn consecutive_failures_counts_only_failures_since_the_last_import() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        let push = |kind: EpisodeHistoryKind, secs: i64| {
            let repo = &repo;
            async move {
                repo.record(&NewEpisodeHistory {
                    episode_id,
                    kind,
                    release_title: None,
                    quality: None,
                    error: None,
                    grab_id: None,
                    created_at: at(secs),
                })
                .await
                .expect("record");
            }
        };
        // A pre-import failure, an import that resets the streak, then three
        // post-import failures. Only the post-import failures count.
        push(EpisodeHistoryKind::Failed, 100).await;
        push(EpisodeHistoryKind::Imported, 200).await;
        push(EpisodeHistoryKind::Failed, 300).await;
        push(EpisodeHistoryKind::Grabbed, 350).await;
        push(EpisodeHistoryKind::Failed, 400).await;
        push(EpisodeHistoryKind::Failed, 500).await;

        let streak = repo
            .consecutive_failures(episode_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(
            ConsecutiveFailures::since(3, at(500)),
            streak,
            "only the three post-import failures count",
        );
    }

    #[tokio::test]
    async fn an_upgrade_ends_the_failure_streak_like_an_import() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        for (kind, secs) in [
            (EpisodeHistoryKind::Imported, 100),
            (EpisodeHistoryKind::Failed, 200),
            (EpisodeHistoryKind::Failed, 300),
            (EpisodeHistoryKind::Upgraded, 400),
            (EpisodeHistoryKind::Failed, 500),
        ] {
            repo.record(&NewEpisodeHistory {
                episode_id,
                kind,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(secs),
            })
            .await
            .expect("record");
        }

        let streak = repo
            .consecutive_failures(episode_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(
            ConsecutiveFailures::since(1, at(500)),
            streak,
            "only the failure after the upgrade counts",
        );
    }

    #[tokio::test]
    async fn consecutive_failures_is_none_without_any_failure() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        repo.record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Imported,
            release_title: None,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(100),
        })
        .await
        .expect("record");
        let streak = repo
            .consecutive_failures(episode_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(ConsecutiveFailures::none(), streak);
    }

    #[tokio::test]
    async fn consecutive_failures_counts_all_failures_when_never_imported() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;
        let repo = storage.episode_history();
        for secs in [100, 200] {
            repo.record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Failed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(secs),
            })
            .await
            .expect("record");
        }
        let streak = repo
            .consecutive_failures(episode_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(ConsecutiveFailures::since(2, at(200)), streak);
    }

    #[tokio::test]
    async fn record_sanitises_a_failed_error() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let episode_id = episode(&storage).await;

        let stored = storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id,
                kind: EpisodeHistoryKind::Failed,
                release_title: Some("Show.S01E01.1080p".to_owned()),
                quality: None,
                error: Some(
                    "tracker refused https://t.example/s3cr3t/announce?passkey=s3cr3t".to_owned(),
                ),
                grab_id: None,
                created_at: at(2),
            })
            .await
            .expect("record")
            .error
            .expect("an error");

        assert!(!stored.contains("s3cr3t"), "passkey persisted: {stored}");
        assert!(
            stored.contains("https://t.example/<redacted>"),
            "the host survives: {stored}"
        );
    }

    #[tokio::test]
    async fn record_with_unknown_episode_violates_fk() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let err = storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id: 9_999,
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: None,
                created_at: at(100),
            })
            .await;
        assert!(err.is_err(), "unknown episode_id must violate the FK");
    }
}
