use super::{MovieMetadataPatch, MovieUpdate, NewMovie, StorageError};
use crate::pool::contention::hold_write_lock;
use crate::storage::Storage;
use crate::test_util::{self, Placement, TestStorage, at, grab_rows, storage};
use crate::where_builder::MovieFilter;
use cider_core::{
    GrabTargetKind, ImdbId, LanguageCode, MediaType, Movie, MovieDetail, QualityProfile,
    QualityTier, TmdbId,
};
use jiff::Timestamp;
use std::collections::HashMap;
use url::Url;

// Every movie needs both to satisfy its foreign keys.
async fn fixtures(storage: &Storage) -> (i64, i64) {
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
    (placement.root_folder_id, placement.quality_profile_id)
}

fn sample(tmdb: u32, title: &str, root_folder_id: i64, quality_profile_id: i64) -> NewMovie {
    NewMovie {
        tmdb_id: TmdbId::try_from(tmdb).expect("valid tmdb id"),
        imdb_id: Some(ImdbId::try_from("tt0137523").expect("valid imdb id")),
        title: title.to_owned(),
        original_title: Some(title.to_owned()),
        original_language: None,
        year: Some(1999),
        runtime_minutes: Some(139),
        overview: Some("An insomniac office worker...".to_owned()),
        genres: vec!["Drama".to_owned(), "Thriller".to_owned()],
        poster_url: Some(Url::parse("https://image.tmdb.org/p.jpg").expect("url")),
        backdrop_url: Some(Url::parse("https://image.tmdb.org/b.jpg").expect("url")),
        monitored: true,
        root_folder_id,
        quality_profile_id,
        in_cinemas_at: Some(at(900)),
        digital_release_at: Some(at(1_000)),
        physical_release_at: None,
        added_at: at(2_000),
    }
}

#[tokio::test]
async fn create_round_trips_every_field_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    let tracked = repo.by_id(created.id).await.expect("by_id").expect("some");
    let loaded = tracked.movie;
    assert_eq!(created, loaded);
    assert_eq!(550, loaded.tmdb_id.get());
    assert_eq!(
        Some("tt0137523"),
        loaded.imdb_id.as_ref().map(ImdbId::as_str)
    );
    assert_eq!(Some(1999), loaded.year);
    assert_eq!(Some(139), loaded.runtime_minutes);
    assert_eq!(
        vec!["Drama".to_owned(), "Thriller".to_owned()],
        loaded.genres
    );
    assert_eq!(Some(at(900)), loaded.in_cinemas_at);
    assert_eq!(Some(at(1_000)), loaded.digital_release_at);
    assert_eq!(None, loaded.physical_release_at);
    assert_eq!(at(2_000), loaded.added_at);
    assert_eq!(None, loaded.last_search_at);
    // A movie with no imported files reports no last-import time.
    assert_eq!(None, tracked.last_imported_at);
}

#[tokio::test]
async fn by_tmdb_id_finds_the_movie() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(603, "The Matrix", root, profile))
        .await
        .expect("create");
    let id = TmdbId::try_from(603_u32).expect("tmdb");
    let loaded = repo.by_tmdb_id(id).await.expect("by_tmdb").expect("some");
    assert_eq!(created.id, loaded.id);
    assert_eq!(
        None,
        repo.by_tmdb_id(TmdbId::try_from(1_u32).expect("tmdb"))
            .await
            .expect("absent"),
    );
}

#[tokio::test]
async fn duplicate_tmdb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    repo.create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("first");
    let err = repo
        .create(&sample(550, "Dup", root, profile))
        .await
        .expect_err("UNIQUE tmdb_id must reject a duplicate");
    assert!(
        matches!(err, StorageError::AlreadyExists(_)),
        "a duplicate tmdb_id must surface as AlreadyExists, got {err:?}",
    );
}

#[tokio::test]
async fn create_with_unknown_root_folder_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_root, profile) = fixtures(&storage).await;
    let err = storage
        .movies()
        .create(&sample(550, "Orphan", 9_999, profile))
        .await;
    assert!(err.is_err(), "unknown root_folder_id must violate the FK");
}

#[tokio::test]
async fn list_filters_by_monitored_and_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let mut watched = sample(1, "The Matrix", root, profile);
    watched.monitored = true;
    repo.create(&watched).await.expect("matrix");
    let mut unwatched = sample(2, "Matrix Reloaded", root, profile);
    unwatched.monitored = false;
    repo.create(&unwatched).await.expect("reloaded");
    let mut other = sample(3, "Inception", root, profile);
    other.monitored = true;
    repo.create(&other).await.expect("inception");

    let monitored = repo
        .list(&MovieFilter {
            monitored: Some(true),
            ..MovieFilter::default()
        })
        .await
        .expect("list monitored");
    assert_eq!(2, monitored.len());

    let titled = repo
        .list(&MovieFilter {
            title_contains: Some("Matrix".to_owned()),
            ..MovieFilter::default()
        })
        .await
        .expect("list titled");
    assert_eq!(2, titled.len());
    // ORDER BY title: "Matrix Reloaded" < "The Matrix".
    assert_eq!("Matrix Reloaded", titled[0].movie.title);
    assert_eq!("The Matrix", titled[1].movie.title);

    let lowercase = repo
        .list(&MovieFilter {
            title_contains: Some("matrix".to_owned()),
            ..MovieFilter::default()
        })
        .await
        .expect("list titled lowercase");
    assert_eq!(2, lowercase.len(), "the title filter ignores ASCII case");
}

#[tokio::test]
async fn list_filters_by_year_range_and_empty_filter_lists_all() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let mut old = sample(1, "Old", root, profile);
    old.year = Some(1990);
    repo.create(&old).await.expect("old");
    let mut mid = sample(2, "Mid", root, profile);
    mid.year = Some(2000);
    repo.create(&mid).await.expect("mid");
    let mut new = sample(3, "New", root, profile);
    new.year = Some(2010);
    repo.create(&new).await.expect("new");

    let ranged = repo
        .list(&MovieFilter {
            year_min: Some(1995),
            year_max: Some(2005),
            ..MovieFilter::default()
        })
        .await
        .expect("list ranged");
    assert_eq!(1, ranged.len());
    assert_eq!("Mid", ranged[0].movie.title);

    let all = repo.list(&MovieFilter::default()).await.expect("list all");
    assert_eq!(3, all.len());
}

#[tokio::test]
async fn list_title_filter_treats_wildcards_literally() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    repo.create(&sample(1, "100% Wolf", root, profile))
        .await
        .expect("wolf");
    repo.create(&sample(2, "Inception", root, profile))
        .await
        .expect("inception");
    // A bare `%` would match everything if unescaped; escaped, it matches
    // only the literal `%`.
    let hit = repo
        .list(&MovieFilter {
            title_contains: Some("100%".to_owned()),
            ..MovieFilter::default()
        })
        .await
        .expect("list");
    assert_eq!(1, hit.len());
    assert_eq!("100% Wolf", hit[0].movie.title);
}

#[tokio::test]
async fn list_released_within_keeps_movies_with_any_release_in_the_window() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let dated = |tmdb, title, dates: [Option<i64>; 3]| {
        let mut movie = sample(tmdb, title, root, profile);
        movie.in_cinemas_at = dates[0].map(at);
        movie.digital_release_at = dates[1].map(at);
        movie.physical_release_at = dates[2].map(at);
        movie
    };
    for movie in [
        dated(1, "Cinema", [Some(100), None, None]),
        dated(2, "Digital", [None, Some(150), Some(900)]),
        dated(3, "Physical", [Some(10), None, Some(199)]),
        dated(4, "Window end", [Some(200), Some(300), None]),
        dated(5, "Undated", [None, None, None]),
    ] {
        repo.create(&movie).await.expect("movie");
    }

    let listed = repo
        .list(&MovieFilter {
            released_within: Some(at(100)..at(200)),
            ..MovieFilter::default()
        })
        .await
        .expect("list");

    assert_eq!(
        vec!["Cinema", "Digital", "Physical"],
        listed
            .iter()
            .map(|tracked| tracked.movie.title.as_str())
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn list_monitored_orders_never_searched_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let searched = repo
        .create(&sample(1, "Searched", root, profile))
        .await
        .expect("searched");
    repo.mark_searched(searched.id, at(5_000))
        .await
        .expect("mark");
    let never = repo
        .create(&sample(2, "Never", root, profile))
        .await
        .expect("never");
    let mut unmonitored = sample(3, "Unmonitored", root, profile);
    unmonitored.monitored = false;
    repo.create(&unmonitored).await.expect("unmonitored");

    let candidates = repo.list_monitored().await.expect("list monitored");
    assert_eq!(2, candidates.len(), "unmonitored excluded");
    assert_eq!(never.id, candidates[0].id, "never-searched sorts first");
    assert_eq!(searched.id, candidates[1].id);
}

#[tokio::test]
async fn update_patches_monitored_and_profile() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let other_profile = test_util::seed_quality_profile(
        &storage,
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "Other",
                MediaType::Movies,
                &[QualityTier::WebDl720p],
                QualityTier::WebDl720p,
            )
        },
    )
    .await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &MovieUpdate {
                monitored: Some(false),
                quality_profile_id: Some(other_profile),
                ..MovieUpdate::default()
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert!(!updated.monitored);
    assert_eq!(other_profile, updated.quality_profile_id);
    assert_eq!(created.tmdb_id, updated.tmdb_id);
    assert_eq!(created.root_folder_id, updated.root_folder_id);
}

#[tokio::test]
async fn update_single_field_leaves_the_rest_unchanged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let other_root =
        test_util::seed_root_folder(&storage, "/data/movies2", MediaType::Movies).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &MovieUpdate {
                root_folder_id: Some(other_root),
                ..MovieUpdate::default()
            },
        )
        .await
        .expect("update")
        .expect("some");
    // Only root_folder_id changed; the whole record is otherwise identical
    // to the created movie.
    let expected = Movie {
        root_folder_id: other_root,
        ..created
    };
    assert_eq!(expected, updated);
}

#[tokio::test]
async fn set_monitored_flips_only_the_flag() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");

    let found = repo.set_monitored(created.id, false).await.expect("set");

    let expected = Movie {
        monitored: false,
        ..created.clone()
    };
    assert_eq!(
        (true, Some(expected)),
        (
            found,
            repo.by_id(created.id)
                .await
                .expect("by_id")
                .map(|tracked| tracked.movie),
        ),
    );
}

#[tokio::test]
async fn set_monitored_to_the_stored_value_reports_no_flip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");

    assert!(
        !repo
            .set_monitored(created.id, created.monitored)
            .await
            .expect("set"),
        "writing the flag the movie already holds is not a flip",
    );
}

#[tokio::test]
async fn set_monitored_on_a_missing_row_reports_no_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        !storage
            .movies()
            .set_monitored(9_999, false)
            .await
            .expect("set"),
    );
}

#[tokio::test]
async fn a_placement_edit_racing_an_unmonitor_keeps_it_and_records_no_remonitor() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let other_profile = test_util::seed_quality_profile(
        &storage,
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "Other",
                MediaType::Movies,
                &[QualityTier::WebDl720p],
                QualityTier::WebDl720p,
            )
        },
    )
    .await;
    let movie_id = storage
        .movies()
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create")
        .id;

    let mut unmonitor = hold_write_lock(storage.pool()).await;
    sqlx::query("UPDATE movies SET monitored = 0 WHERE id = ?1")
        .bind(movie_id)
        .execute(&mut *unmonitor.holder)
        .await
        .expect("unmonitor inside the held transaction");
    let edit = MovieUpdate {
        quality_profile_id: Some(other_profile),
        ..MovieUpdate::default()
    };
    let edited = unmonitor
        .run(storage.movies().update(movie_id, &edit))
        .await
        .expect("the movie row exists");

    let remonitored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM activity_event
              WHERE subject_kind = 'movie' AND subject_id = ?1 AND kind = 'remonitored'",
    )
    .bind(movie_id)
    .fetch_one(storage.pool().read())
    .await
    .expect("count remonitored events");
    // The race touches only these: every other column is the edit's own,
    // covered by the single-field update test.
    assert_eq!(
        (false, other_profile, 0),
        (edited.monitored, edited.quality_profile_id, remonitored),
        "the edit lands its profile and leaves the concurrent unmonitor alone",
    );
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .movies()
        .update(9_999, &MovieUpdate::default())
        .await
        .expect("update");
    assert_eq!(None, result);
}

fn refreshed_patch() -> MovieMetadataPatch {
    MovieMetadataPatch {
        imdb_id: Some(ImdbId::try_from("tt9999999").expect("valid imdb id")),
        title: "Fight Club (Director's Cut)".to_owned(),
        original_title: Some("Der Fight Club".to_owned()),
        original_language: None,
        year: Some(2000),
        runtime_minutes: Some(151),
        overview: Some("A refreshed synopsis.".to_owned()),
        genres: vec!["Drama".to_owned()],
        poster_url: Some(Url::parse("https://image.tmdb.org/new-p.jpg").expect("url")),
        backdrop_url: Some(Url::parse("https://image.tmdb.org/new-b.jpg").expect("url")),
        in_cinemas_at: Some(at(1_500)),
        digital_release_at: Some(at(1_600)),
        physical_release_at: Some(at(1_700)),
    }
}

// `update_metadata` overwrites exactly the metadata columns from the
// patch and preserves the operator-owned placement + identity. The
// whole-value assertion is one check that proves both halves at once — every
// metadata field equals the patch, every other field equals the created
// movie (monitored / root_folder_id / quality_profile_id /
// tmdb_id / added_at are all in the `..created` remainder).
#[tokio::test]
async fn update_metadata_refreshes_metadata_fields_and_preserves_placement() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    let patch = refreshed_patch();
    let updated = repo
        .update_metadata(created.id, &patch, at(9_000))
        .await
        .expect("update_metadata")
        .expect("some");
    let expected = Movie {
        imdb_id: patch.imdb_id.clone(),
        title: patch.title.clone(),
        original_title: patch.original_title.clone(),
        year: patch.year,
        runtime_minutes: patch.runtime_minutes,
        overview: patch.overview.clone(),
        genres: patch.genres.clone(),
        poster_url: patch.poster_url.clone(),
        backdrop_url: patch.backdrop_url.clone(),
        in_cinemas_at: patch.in_cinemas_at,
        digital_release_at: patch.digital_release_at,
        physical_release_at: patch.physical_release_at,
        ..created
    };
    assert_eq!(expected, updated);
}

fn code(raw: &str) -> LanguageCode {
    LanguageCode::parse(raw).expect("valid language code")
}

async fn movie_in(storage: &Storage, original_language: Option<&str>) -> i64 {
    let (root, profile) = fixtures(storage).await;
    let mut movie = sample(550, "Fight Club", root, profile);
    movie.original_language = original_language.map(code);
    storage
        .movies()
        .create(&movie)
        .await
        .expect("create the movie")
        .id
}

async fn stored_language(storage: &Storage, id: i64) -> Option<LanguageCode> {
    storage
        .movies()
        .by_id(id)
        .await
        .expect("read the movie")
        .expect("the movie exists")
        .movie
        .original_language
}

#[tokio::test]
async fn create_round_trips_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let id = movie_in(&storage, Some("ko")).await;

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
    assert_eq!(
        Some(code("ko")),
        stored_language(&storage, id).await,
        "create stores the original language and a read returns it",
    );
}

#[tokio::test]
async fn list_returns_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = movie_in(&storage, Some("it")).await;

    let listed = storage
        .movies()
        .list(&MovieFilter::default())
        .await
        .expect("list the movies");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
    assert_eq!(
        vec![(id, Some(code("it")))],
        listed
            .into_iter()
            .map(|tracked| (tracked.movie.id, tracked.movie.original_language))
            .collect::<Vec<_>>(),
        "the dynamic list read returns the stored original language",
    );
}

#[tokio::test]
async fn update_metadata_writes_a_supplied_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = movie_in(&storage, Some("it")).await;
    let patch = MovieMetadataPatch {
        original_language: Some(code("en")),
        ..refreshed_patch()
    };

    let updated = storage
        .movies()
        .update_metadata(id, &patch, at(9_000))
        .await
        .expect("refresh the movie metadata")
        .expect("the refreshed movie exists");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
    assert_eq!(
        (Some(code("en")), Some(code("en"))),
        (
            updated.original_language,
            stored_language(&storage, id).await
        ),
        "a refresh whose provider supplies an original language overwrites the stored one",
    );
}

#[tokio::test]
async fn update_metadata_keeps_the_stored_language_when_the_provider_has_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = movie_in(&storage, Some("en")).await;
    let patch = MovieMetadataPatch {
        original_language: None,
        ..refreshed_patch()
    };

    let updated = storage
        .movies()
        .update_metadata(id, &patch, at(9_000))
        .await
        .expect("refresh the movie metadata")
        .expect("the refreshed movie exists");

    // Only `original_language` is compared; every other column is pinned by
    // `create_round_trips_every_field_by_id` and
    // `update_metadata_refreshes_metadata_fields_and_preserves_placement`.
    assert_eq!(
        (Some(code("en")), Some(code("en"))),
        (
            updated.original_language,
            stored_language(&storage, id).await
        ),
        "a refresh whose provider has no original language keeps the stored one",
    );
}

#[tokio::test]
async fn an_unreadable_stored_original_language_is_malformed_data() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = movie_in(&storage, None).await;
    sqlx::query("UPDATE movies SET original_language = 'eng' WHERE id = ?1")
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("store an unreadable original language");

    let read = storage.movies().by_id(id).await;

    assert!(
        matches!(read, Err(StorageError::MalformedData(ref message)) if message.contains("eng")),
        "a stored original language that is not two letters is malformed data, got {read:?}",
    );
}

#[tokio::test]
async fn a_title_that_is_not_utf8_fails_the_list_not_the_task() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = movie_in(&storage, None).await;
    sqlx::query("UPDATE movies SET title = CAST(X'FF' AS TEXT) WHERE id = ?1")
        .bind(id)
        .execute(storage.pool().write())
        .await
        .expect("store a title that is not UTF-8");

    let read = storage.movies().list(&MovieFilter::default()).await;

    assert!(
        matches!(
            read,
            Err(StorageError::Query {
                source: sqlx::Error::ColumnDecode { .. }
            })
        ),
        "a stored title that is not UTF-8 fails the list with a decode error, got {read:?}",
    );
}

fn detail_in(language: &str) -> MovieDetail {
    MovieDetail {
        title: "Parasite".to_owned(),
        original_title: Some("기생충".to_owned()),
        year: Some(2019),
        runtime_minutes: Some(132),
        imdb_id: None,
        overview: None,
        genres: Vec::new(),
        in_cinemas_at: None,
        digital_release_at: None,
        physical_release_at: None,
        poster_url: None,
        backdrop_url: None,
        language: Some(language.to_owned()),
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    }
}

#[test]
fn the_metadata_patch_parses_the_detail_language() {
    // Only `original_language` is compared; the other patch fields are copied
    // from the detail unchanged.
    assert_eq!(
        (Some(code("ko")), None),
        (
            MovieMetadataPatch::from(detail_in("ko")).original_language,
            MovieMetadataPatch::from(detail_in("eng")).original_language,
        ),
        "the patch carries a two-letter detail language as a code and an unreadable one \
             as unknown",
    );
}

// `update_metadata` stamps `metadata_refreshed_at`, which is the sole
// signal that removes a poster-less movie from the art-backfill candidate
// set. The patch keeps `poster_url` NULL, so nothing but the stamp can drop
// the movie from the set — isolating the stamp.
#[tokio::test]
async fn update_metadata_stamp_removes_the_backfill_candidate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let mut bare = sample(550, "Fight Club", root, profile);
    bare.poster_url = None;
    let created = repo.create(&bare).await.expect("create");
    assert!(
        repo.list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .any(|movie| movie.id == created.id),
        "a poster-less, never-refreshed movie starts as a backfill candidate",
    );

    let mut patch = refreshed_patch();
    patch.poster_url = None;
    repo.update_metadata(created.id, &patch, at(9_000))
        .await
        .expect("update_metadata")
        .expect("some");

    assert!(
        !repo
            .list_art_backfill_candidates()
            .await
            .expect("candidates")
            .iter()
            .any(|movie| movie.id == created.id),
        "the metadata_refreshed_at stamp removes the movie from the candidate set",
    );
}

#[tokio::test]
async fn release_refresh_candidates_are_stale_wanted_movies_never_refreshed_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let never = repo
        .create(&sample(1, "Never", root, profile))
        .await
        .expect("never");
    let stale = repo
        .create(&sample(2, "Stale", root, profile))
        .await
        .expect("stale");
    repo.mark_metadata_refreshed(stale.id, at(100))
        .await
        .expect("stamp stale");
    let boundary = repo
        .create(&sample(3, "Boundary", root, profile))
        .await
        .expect("boundary");
    repo.mark_metadata_refreshed(boundary.id, at(500))
        .await
        .expect("stamp boundary");
    let fresh = repo
        .create(&sample(4, "Fresh", root, profile))
        .await
        .expect("fresh");
    repo.mark_metadata_refreshed(fresh.id, at(501))
        .await
        .expect("stamp fresh");
    let filed = repo
        .create(&sample(5, "Filed", root, profile))
        .await
        .expect("filed");
    storage
        .movie_files()
        .insert(&test_util::movie_file(
            filed.id,
            "/data/movies/filed.mkv".to_owned(),
            1,
            QualityTier::WebDl1080p,
            at(5),
        ))
        .await
        .expect("movie file");
    let mut unmonitored = sample(6, "Unmonitored", root, profile);
    unmonitored.monitored = false;
    repo.create(&unmonitored).await.expect("unmonitored");
    let mut art_owned = sample(7, "Poster-less", root, profile);
    art_owned.poster_url = None;
    repo.create(&art_owned).await.expect("poster-less");
    let ids = |movies: Vec<Movie>| movies.into_iter().map(|movie| movie.id).collect::<Vec<_>>();

    assert_eq!(
        vec![never.id, stale.id, boundary.id],
        ids(repo
            .list_release_refresh_candidates(at(500), 10)
            .await
            .expect("candidates")),
        "monitored, file-less movies refreshed at or before the cutoff, never-refreshed \
             first; a poster-less never-refreshed row is left to the art-backfill set",
    );
    assert_eq!(
        vec![never.id, stale.id],
        ids(repo
            .list_release_refresh_candidates(at(500), 2)
            .await
            .expect("candidates")),
        "the limit keeps the never-refreshed and stalest rows",
    );
}

#[tokio::test]
async fn update_metadata_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .movies()
        .update_metadata(9_999, &refreshed_patch(), at(9_000))
        .await
        .expect("update_metadata");
    assert_eq!(None, result);
}

#[tokio::test]
async fn mark_searched_stamps_last_search_at() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    repo.mark_searched(created.id, at(4_242))
        .await
        .expect("mark");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(at(4_242)), loaded.movie.last_search_at);
}

#[tokio::test]
async fn last_imported_at_reports_the_most_recent_file_added_at() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let with_files = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("with files");
    let without_files = repo
        .create(&sample(603, "The Matrix", root, profile))
        .await
        .expect("without files");
    // Two files at different times — the later one wins.
    for (path, secs) in [("/lib/fc-720.mkv", 3_000), ("/lib/fc-1080.mkv", 5_000)] {
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                with_files.id,
                path.to_owned(),
                1_024,
                QualityTier::WebDl1080p,
                at(secs),
            ))
            .await
            .expect("insert file");
    }

    let tracked = repo
        .by_id(with_files.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(
        Some(at(5_000)),
        tracked.last_imported_at,
        "by_id must report the max file added_at",
    );
    let none = repo
        .by_id(without_files.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(
        None, none.last_imported_at,
        "a movie with no files reports no last-import time",
    );

    // The list read computes the same derived column.
    let listed = repo.list(&MovieFilter::default()).await.expect("list");
    let by_id: std::collections::HashMap<i64, Option<Timestamp>> = listed
        .into_iter()
        .map(|t| (t.movie.id, t.last_imported_at))
        .collect();
    assert_eq!(Some(&Some(at(5_000))), by_id.get(&with_files.id));
    assert_eq!(Some(&None), by_id.get(&without_files.id));
}

#[tokio::test]
async fn aggregates_report_total_size_and_largest_file_quality() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let with_files = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("with files");
    let without_files = repo
        .create(&sample(603, "The Matrix", root, profile))
        .await
        .expect("without files");
    // A smaller 720p file and a larger 1080p file: the total is their sum,
    // and the reported quality is the largest file's (ORDER BY size DESC).
    for (path, size, quality) in [
        ("/lib/fc-720.mkv", 1_000_000_000_u64, QualityTier::WebDl720p),
        (
            "/lib/fc-1080.mkv",
            3_000_000_000_u64,
            QualityTier::WebDl1080p,
        ),
    ] {
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                with_files.id,
                path.to_owned(),
                size,
                quality,
                at(100),
            ))
            .await
            .expect("insert file");
    }

    let tracked = repo
        .by_id(with_files.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(Some(4_000_000_000), tracked.total_size_bytes);
    assert_eq!(
        Some(QualityTier::WebDl1080p),
        tracked.quality,
        "quality is the largest file's tier",
    );

    let none = repo
        .by_id(without_files.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(None, none.total_size_bytes);
    assert_eq!(None, none.quality);

    // The list read computes the same aggregates.
    let listed = repo.list(&MovieFilter::default()).await.expect("list");
    let by_id: std::collections::HashMap<i64, (Option<u64>, Option<QualityTier>)> = listed
        .into_iter()
        .map(|t| (t.movie.id, (t.total_size_bytes, t.quality)))
        .collect();
    assert_eq!(
        Some(&(Some(4_000_000_000), Some(QualityTier::WebDl1080p))),
        by_id.get(&with_files.id),
    );
    assert_eq!(Some(&(None, None)), by_id.get(&without_files.id));
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let created = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create");
    let _ = repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

async fn movie_with_grabs(storage: &Storage) -> (i64, grab_rows::GrabRows) {
    let (root, profile) = fixtures(storage).await;
    let repo = storage.movies();
    let doomed = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("create the deleted movie")
        .id;
    let bystander = repo
        .create(&sample(603, "The Matrix", root, profile))
        .await
        .expect("create the bystander movie")
        .id;
    let rows = grab_rows::seed(
        storage,
        &[
            grab_rows::target(GrabTargetKind::Movie, doomed),
            grab_rows::target(GrabTargetKind::Movie, bystander),
            grab_rows::target(GrabTargetKind::Series, doomed),
        ],
    )
    .await;
    (doomed, rows)
}

#[tokio::test]
async fn a_movie_delete_that_fails_leaves_its_grabs_and_blocklist_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (doomed, seeded) = movie_with_grabs(&storage).await;
    grab_rows::arm_delete_fault(&storage, "movies").await;
    let failed = storage.movies().delete(doomed).await.is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "movies").await;

    let _ = storage
        .movies()
        .delete(doomed)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            seeded.clone(),
            grab_rows::after_delete(seeded, &[grab_rows::target(GrabTargetKind::Movie, doomed)]),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "a movie delete whose row delete fails retires and detaches nothing, in one \
             transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn titles_for_names_only_the_movies_asked_for() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let mut ids = Vec::new();
    for (tmdb_id, title) in [
        (550, "Fight Club"),
        (603, "The Matrix"),
        (680, "Pulp Fiction"),
    ] {
        let movie = repo.create(&sample(tmdb_id, title, root, profile)).await;
        ids.push(movie.expect("movie").id);
    }

    let titles = repo
        .titles_for(&[ids[2], ids[0], 9_999])
        .await
        .expect("titles_for");

    assert_eq!(
        HashMap::from([
            (ids[0], "Fight Club".to_owned()),
            (ids[2], "Pulp Fiction".to_owned()),
        ]),
        titles,
        "a movie not asked for and an id of no movie have no entry",
    );
}

#[tokio::test]
async fn posters_for_returns_posters_only_for_movies_that_have_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let repo = storage.movies();
    let with_poster = repo
        .create(&sample(550, "Fight Club", root, profile))
        .await
        .expect("with poster");
    let mut bare = sample(603, "The Matrix", root, profile);
    bare.poster_url = None;
    let bare = repo.create(&bare).await.expect("no poster");

    let posters = repo
        .posters_for(&[with_poster.id, bare.id, 9_999])
        .await
        .expect("posters_for");
    assert_eq!(
        Some(&"https://image.tmdb.org/p.jpg".to_owned()),
        posters.get(&with_poster.id),
    );
    assert!(
        !posters.contains_key(&bare.id),
        "a movie with no stored poster is absent from the map",
    );
    assert!(
        !posters.contains_key(&9_999),
        "an absent movie id is absent from the map",
    );
    assert_eq!(1, posters.len());
}

#[tokio::test]
async fn posters_for_empty_slice_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .movies()
            .posters_for(&[])
            .await
            .expect("posters_for")
            .is_empty()
    );
}
