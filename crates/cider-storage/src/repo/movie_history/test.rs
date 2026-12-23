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
                        "import conflict: /movies/Movie (1999)/Movie.mkv already exists".to_owned()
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
