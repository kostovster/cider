//! Movie-history persistence — the per-movie audit trail.
//!
//! The repo maps the domain [`MovieHistory`] ([`MovieHistoryKind`] event,
//! `Timestamp` `created_at`) to/from SQLite scalar columns; the event is
//! the [`MovieHistoryKind::as_str`] storage-contract string, parsed back with
//! a typed error on an unrecognised value. A history row's `movie_id` is `ON
//! DELETE CASCADE`, so a movie's trail is removed with the movie.

use cider_core::{FailureReason, MovieHistory, MovieHistoryKind};
use jiff::Timestamp;
use sqlx::{Executor, Sqlite};

use super::convert::{datetime_to_unix, unix_to_datetime};
use super::failure_backoff::{ConsecutiveFailures, MOVIE_STREAK_ENDS};
use crate::error::StorageError;
use crate::pool::Pool;
use crate::redact;

/// Input to [`MovieHistoryRepo::insert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovieHistory {
    /// Owning movie.
    pub movie_id: i64,
    /// What happened.
    pub event: MovieHistoryKind,
    /// Free-form human detail, when present.
    pub detail: Option<String>,
    /// When the event occurred.
    pub created_at: Timestamp,
}

/// A movie failure to record once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovieFailure<'a> {
    /// Grab `grab_id` of `release_title` retired for `reason`; recorded only
    /// while that grab still names the movie.
    Retired {
        grab_id: i64,
        reason: &'a FailureReason,
        release_title: &'a str,
    },
    /// An import found another file at `destination`.
    ImportConflict { destination: &'a str },
}

struct MovieHistoryRow {
    id: i64,
    movie_id: i64,
    event: String,
    detail: Option<String>,
    created_at: i64,
}

/// Persistence for the `movie_history` table.
pub struct MovieHistoryRepo<'a> {
    pool: &'a Pool,
}

impl<'a> MovieHistoryRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a history row and return the stored record.
    ///
    /// A [`MovieHistoryKind::Failed`] row's `detail` is sanitised on the way in
    /// (the redact module's [`crate::ClientReportedError`] fold): it is the one
    /// event whose prose quotes the download client's own error, and a tracker
    /// refusal quotes its announce URL back.
    ///
    /// Every other event's `detail` is **cider-composed**, and is stored
    /// verbatim. It is not therefore all cider-*authored*: an import's detail is
    /// a destination path followed by the names of the media files the feature
    /// choice passed over, which come from inside a torrent. Those are bounded
    /// at the composition site instead (`cider-import`'s `import_detail`: a
    /// per-name character cap and a cap on how many are named), because folding
    /// them here would collapse a long path's own spacing and truncate it for no
    /// gain — and a file name carries no URL for the redactor to act on.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure (an unknown `movie_id`
    /// violates the FK).
    pub async fn insert(&self, history: &NewMovieHistory) -> Result<MovieHistory, StorageError> {
        insert_with(self.pool.write(), history).await
    }

    /// Record `failure` as a `Failed` row on `movie_id` unless the movie's newest
    /// row already is that failure; true when a row was written.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn record_failed_once(
        &self,
        movie_id: i64,
        failure: MovieFailure<'_>,
        created_at: Timestamp,
    ) -> Result<bool, StorageError> {
        let (detail, grab_id) = match failure {
            MovieFailure::Retired {
                grab_id,
                reason,
                release_title,
            } => (format!("{reason} ({release_title})"), Some(grab_id)),
            MovieFailure::ImportConflict { destination } => {
                (super::import_conflict_note(destination), None)
            }
        };
        let detail = redact::sanitize_failure_reason(&detail);
        let failed = MovieHistoryKind::Failed.as_str();
        let created_at = datetime_to_unix(created_at);
        let written = sqlx::query!(
            r#"INSERT INTO movie_history (movie_id, event, detail, created_at)
                   SELECT ?1, ?2, ?3, ?4
                    WHERE (?5 IS NULL OR EXISTS (SELECT 1 FROM grab_history
                                                  WHERE id = ?5 AND movie_id = ?1))
                      AND NOT COALESCE((SELECT h.event = ?2 AND h.detail IS ?3
                                          FROM movie_history h
                                         WHERE h.movie_id = ?1
                                         ORDER BY h.created_at DESC, h.id DESC
                                         LIMIT 1), 0)"#,
            movie_id,
            failed,
            detail,
            created_at,
            grab_id,
        )
        .execute(self.pool.write())
        .await?;
        Ok(written.rows_affected() != 0)
    }

    fn stored_detail(history: &NewMovieHistory) -> Option<String> {
        match history.event {
            MovieHistoryKind::Failed => history
                .detail
                .as_deref()
                .map(redact::sanitize_failure_reason),
            _ => history.detail.clone(),
        }
    }

    /// List `movie_id`'s history, newest first then by id.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn by_movie(&self, movie_id: i64) -> Result<Vec<MovieHistory>, StorageError> {
        let rows = sqlx::query_as!(
            MovieHistoryRow,
            r#"SELECT
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   event,
                   detail AS "detail?: String",
                   created_at AS "created_at!: i64"
               FROM movie_history
               WHERE movie_id = ?1
               ORDER BY created_at DESC, id DESC"#,
            movie_id,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The movie's consecutive import/grab failures: the `Failed` rows recorded
    /// after its newest `Imported` or `Upgraded` row (all of them when it has
    /// neither), with the newest failure's time; [`ConsecutiveFailures::none`]
    /// when there is none.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] on a timestamp decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn consecutive_failures(
        &self,
        movie_id: i64,
    ) -> Result<ConsecutiveFailures, StorageError> {
        let failed = MovieHistoryKind::Failed.as_str();
        let [imported, upgraded] = MOVIE_STREAK_ENDS.map(MovieHistoryKind::as_str);
        let floor = i64::MIN;
        let row = sqlx::query!(
            r#"SELECT
                   COUNT(*) AS "count!: u32",
                   MAX(created_at) AS "last_failed_at?: i64"
               FROM movie_history
               WHERE movie_id = ?1
                 AND event = ?2
                 AND created_at > COALESCE(
                     (SELECT MAX(created_at) FROM movie_history
                      WHERE movie_id = ?1 AND event IN (?3, ?5)),
                     ?4)"#,
            movie_id,
            failed,
            imported,
            floor,
            upgraded,
        )
        .fetch_one(self.pool.read())
        .await?;
        ConsecutiveFailures::from_stored(row.count, row.last_failed_at)
    }

    fn decode_row(row: MovieHistoryRow) -> Result<MovieHistory, StorageError> {
        let event = MovieHistoryKind::parse(&row.event).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown movie_history event {:?}", row.event))
        })?;
        Ok(MovieHistory {
            id: row.id,
            movie_id: row.movie_id,
            event,
            detail: row.detail,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

/// [`MovieHistoryRepo::insert`] on a caller-supplied executor — the same
/// `detail` handling and the same stored row — so a unit of work in a sibling
/// repo can record history inside its own transaction.
///
/// # Errors
/// As [`MovieHistoryRepo::insert`].
pub(super) async fn insert_with<'executor, E>(
    executor: E,
    history: &NewMovieHistory,
) -> Result<MovieHistory, StorageError>
where
    E: Executor<'executor, Database = Sqlite>,
{
    let event = history.event.as_str();
    let detail = MovieHistoryRepo::stored_detail(history);
    let created_at = datetime_to_unix(history.created_at);
    let row = sqlx::query_as!(
        MovieHistoryRow,
        r#"INSERT INTO movie_history (movie_id, event, detail, created_at)
               VALUES (?1, ?2, ?3, ?4)
               RETURNING
                   id AS "id!: i64",
                   movie_id AS "movie_id!: i64",
                   event,
                   detail AS "detail?: String",
                   created_at AS "created_at!: i64""#,
        history.movie_id,
        event,
        detail,
        created_at,
    )
    .fetch_one(executor)
    .await?;
    MovieHistoryRepo::decode_row(row)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{ConsecutiveFailures, MovieFailure, NewMovieHistory};
    use crate::repo::movie::NewMovie;
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, at, storage};
    use cider_core::{FailureReason, MediaType, MovieHistoryKind, QualityTier};

    async fn movie(storage: &Storage, tmdb: u32) -> i64 {
        let placement = Placement::seed(
            storage,
            &format!("/data/movies-{tmdb}"),
            test_util::quality_profile(
                &format!("Test-{tmdb}"),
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
                ..test_util::new_movie(tmdb, &format!("Movie {tmdb}"), placement)
            })
            .await
            .expect("movie");
        created.id
    }

    async fn grab_of(storage: &Storage, movie_id: i64) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO grab_history (release_id, title, download_client, movie_id, status,
                                       grabbed_at)
                  VALUES ('rid', 'Movie.1999.1080p', 1, ?1, 'grabbed', 1)
               RETURNING id",
        )
        .bind(movie_id)
        .fetch_one(storage.pool().write())
        .await
        .expect("the grab is seeded")
    }

    async fn rows(storage: &Storage, movie_id: i64) -> Vec<(MovieHistoryKind, Option<String>)> {
        let mut rows: Vec<_> = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("the history reads")
            .into_iter()
            .map(|row| (row.event, row.detail))
            .collect();
        rows.reverse();
        rows
    }

    #[tokio::test]
    async fn a_failure_recorded_again_writes_no_second_row() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let grab_id = grab_of(&storage, movie_id).await;
        let repo = storage.movie_history();
        let retired = MovieFailure::Retired {
            grab_id,
            reason: &FailureReason::Stalled,
            release_title: "Movie.1999.1080p",
        };
        let conflict = MovieFailure::ImportConflict {
            destination: "/movies/Movie  (1999)/Movie.mkv",
        };

        let mut written = Vec::new();
        for (failure, secs) in [
            (retired, 100),
            (retired, 200),
            (conflict, 300),
            (conflict, 400),
        ] {
            written.push(
                repo.record_failed_once(movie_id, failure, at(secs))
                    .await
                    .expect("the failure is judged"),
            );
        }

        assert_eq!(
            (
                vec![true, false, true, false],
                vec![
                    (
                        MovieHistoryKind::Failed,
                        Some(format!("{} (Movie.1999.1080p)", FailureReason::Stalled))
                    ),
                    (
                        MovieHistoryKind::Failed,
                        Some(
                            "import conflict: /movies/Movie (1999)/Movie.mkv already exists"
                                .to_owned()
                        )
                    ),
                ],
            ),
            (written, rows(&storage, movie_id).await),
            "a failure whose stored detail the newest row already holds, a folded path included, \
             writes nothing",
        );
    }

    #[tokio::test]
    async fn a_failure_lands_again_after_a_newer_row_of_another_key_or_kind() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let repo = storage.movie_history();
        let conflict_at = |destination| MovieFailure::ImportConflict { destination };

        let mut written = Vec::new();
        for (destination, secs) in [
            ("/movies/a.mkv", 100),
            ("/movies/b.mkv", 200),
            ("/movies/a.mkv", 300),
        ] {
            written.push(
                repo.record_failed_once(movie_id, conflict_at(destination), at(secs))
                    .await
                    .expect("the conflict is judged"),
            );
        }
        repo.insert(&NewMovieHistory {
            movie_id,
            event: MovieHistoryKind::Grabbed,
            detail: None,
            created_at: at(400),
        })
        .await
        .expect("the grab is recorded");
        written.push(
            repo.record_failed_once(movie_id, conflict_at("/movies/a.mkv"), at(500))
                .await
                .expect("the conflict is judged"),
        );

        assert_eq!(
            (vec![true, true, true, true], 5),
            (written, rows(&storage, movie_id).await.len()),
            "only the newest row decides, so another destination or another kind in between \
             lets the same conflict land again",
        );
    }

    #[tokio::test]
    async fn a_retirement_of_a_grab_that_no_longer_names_the_movie_writes_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let grab_id = grab_of(&storage, movie_id).await;
        sqlx::query("UPDATE grab_history SET movie_id = NULL WHERE id = ?1")
            .bind(grab_id)
            .execute(storage.pool().write())
            .await
            .expect("the grab is detached");

        let written = storage
            .movie_history()
            .record_failed_once(
                movie_id,
                MovieFailure::Retired {
                    grab_id,
                    reason: &FailureReason::Stalled,
                    release_title: "Movie.1999.1080p",
                },
                at(100),
            )
            .await
            .expect("the retirement is judged");

        assert_eq!(
            (false, Vec::new()),
            (written, rows(&storage, movie_id).await),
            "a grab a delete detached since it was read records nothing on the movie now",
        );
    }

    #[tokio::test]
    async fn insert_round_trips_each_kind() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let repo = storage.movie_history();
        for (idx, kind) in MovieHistoryKind::ALL.into_iter().enumerate() {
            let created_at = at(100 + i64::try_from(idx).expect("small index"));
            let created = repo
                .insert(&NewMovieHistory {
                    movie_id,
                    event: kind,
                    detail: Some(format!("detail {kind}")),
                    created_at,
                })
                .await
                .expect("insert");
            assert_eq!(kind, created.event);
        }
        let listed = repo.by_movie(movie_id).await.expect("by_movie");
        assert_eq!(MovieHistoryKind::ALL.len(), listed.len());
    }

    #[tokio::test]
    async fn insert_sanitises_a_failed_detail() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;

        let stored = storage
            .movie_history()
            .insert(&NewMovieHistory {
                movie_id,
                event: MovieHistoryKind::Failed,
                detail: Some(
                    "tracker refused https://t.example/s3cr3t/announce?passkey=s3cr3t".to_owned(),
                ),
                created_at: at(2),
            })
            .await
            .expect("insert")
            .detail
            .expect("a detail");

        assert!(!stored.contains("s3cr3t"), "passkey persisted: {stored}");
        assert!(
            stored.contains("https://t.example/<redacted>"),
            "the host survives: {stored}"
        );
    }

    #[tokio::test]
    async fn by_movie_orders_newest_first() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let repo = storage.movie_history();
        let older = repo
            .insert(&NewMovieHistory {
                movie_id,
                event: MovieHistoryKind::Grabbed,
                detail: None,
                created_at: at(100),
            })
            .await
            .expect("older");
        let newer = repo
            .insert(&NewMovieHistory {
                movie_id,
                event: MovieHistoryKind::Imported,
                detail: None,
                created_at: at(200),
            })
            .await
            .expect("newer");
        let listed = repo.by_movie(movie_id).await.expect("by_movie");
        assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
    }

    #[tokio::test]
    async fn consecutive_failures_counts_only_failures_since_the_last_import() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let repo = storage.movie_history();
        let insert = |event: MovieHistoryKind, secs: i64| {
            let repo = &repo;
            async move {
                repo.insert(&NewMovieHistory {
                    movie_id,
                    event,
                    detail: None,
                    created_at: at(secs),
                })
                .await
                .expect("insert");
            }
        };
        insert(MovieHistoryKind::Failed, 100).await;
        insert(MovieHistoryKind::Imported, 200).await;
        insert(MovieHistoryKind::Failed, 300).await;
        insert(MovieHistoryKind::Failed, 450).await;

        let streak = repo
            .consecutive_failures(movie_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(
            ConsecutiveFailures::since(2, at(450)),
            streak,
            "only the two post-import failures count",
        );
    }

    #[tokio::test]
    async fn an_upgrade_ends_the_failure_streak_like_an_import() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie(&storage, 1).await;
        let repo = storage.movie_history();
        for (event, secs) in [
            (MovieHistoryKind::Imported, 100),
            (MovieHistoryKind::Failed, 200),
            (MovieHistoryKind::Failed, 300),
            (MovieHistoryKind::Upgraded, 400),
            (MovieHistoryKind::Failed, 500),
        ] {
            repo.insert(&NewMovieHistory {
                movie_id,
                event,
                detail: None,
                created_at: at(secs),
            })
            .await
            .expect("insert");
        }

        let streak = repo
            .consecutive_failures(movie_id)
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
        let movie_id = movie(&storage, 1).await;
        let streak = storage
            .movie_history()
            .consecutive_failures(movie_id)
            .await
            .expect("consecutive_failures");
        assert_eq!(ConsecutiveFailures::none(), streak);
    }
}
