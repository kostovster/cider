#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};

use cider_core::{ImdbId, LanguageCode, MediaType, Movie, MovieDetail, QualityTier, TmdbId};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewMovie, Storage};
use cider_test_support::fake_metadata::MovieCall;
use cider_test_support::{FakeFailure, FakeMetadataProvider};

use super::{BackfillMetrics, backfill_once};

// A movie's stored (cinema, digital, physical) release dates.
type ReleaseDates = (Option<Timestamp>, Option<Timestamp>, Option<Timestamp>);

const MOVIE_TMDB: u32 = 550;

async fn fixtures(storage: &Storage) -> (i64, i64) {
    let Placement {
        root_folder_id,
        quality_profile_id,
    } = Placement::seed(
        storage,
        "/movies",
        test_util::quality_profile(
            "HD",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    (root_folder_id, quality_profile_id)
}

async fn seed_movie(
    storage: &Storage,
    tmdb: u32,
    poster_url: Option<url::Url>,
    root_folder_id: i64,
    quality_profile_id: i64,
) -> Movie {
    let placement = Placement {
        root_folder_id,
        quality_profile_id,
    };
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            poster_url,
            added_at: at(2),
            ..test_util::new_movie(tmdb, &format!("Movie {tmdb}"), placement)
        })
        .await
        .expect("movie")
}

fn detail_with_poster() -> MovieDetail {
    MovieDetail {
        title: "Fight Club".to_owned(),
        original_title: None,
        year: Some(1999),
        runtime_minutes: Some(139),
        imdb_id: Some(ImdbId::try_from("tt0137523").expect("imdb")),
        overview: Some("An insomniac...".to_owned()),
        genres: vec!["Drama".to_owned()],
        in_cinemas_at: None,
        digital_release_at: None,
        physical_release_at: None,
        poster_url: url::Url::parse("https://image.tmdb.org/p.jpg").ok(),
        backdrop_url: url::Url::parse("https://image.tmdb.org/b.jpg").ok(),
        language: Some("en".to_owned()),
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    }
}

fn rate_limited_metadata() -> FakeMetadataProvider {
    [MovieCall::Search, MovieCall::Movie, MovieCall::MovieByImdb]
        .into_iter()
        .fold(FakeMetadataProvider::new(), |fake, call| {
            fake.failing(call, FakeFailure::RateLimited)
        })
}

fn fails_for(failing: TmdbId, inner: FakeMetadataProvider) -> FakeMetadataProvider {
    inner.failing_movie(failing, FakeFailure::Malformed("truncated body".to_owned()))
}

fn tmdb(id: u32) -> TmdbId {
    TmdbId::try_from(id).expect("tmdb")
}

async fn seed_movie_with_art(
    storage: &Storage,
    tmdb_id: u32,
    in_cinemas_at: Option<Timestamp>,
    monitored: bool,
    (root_folder_id, quality_profile_id): (i64, i64),
) -> Movie {
    let placement = Placement {
        root_folder_id,
        quality_profile_id,
    };
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2026),
            poster_url: url::Url::parse("https://image.tmdb.org/have.jpg").ok(),
            monitored,
            in_cinemas_at,
            added_at: at(2),
            ..test_util::new_movie(tmdb_id, &format!("Movie {tmdb_id}"), placement)
        })
        .await
        .expect("movie")
}

fn detail_with_dates(
    in_cinemas_at: Option<Timestamp>,
    digital_release_at: Option<Timestamp>,
) -> MovieDetail {
    MovieDetail {
        in_cinemas_at,
        digital_release_at,
        ..detail_with_poster()
    }
}

async fn stored_movie(storage: &Storage, movie_id: i64) -> Movie {
    storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("read movie")
        .expect("movie present")
        .movie
}

// The re-dating tests compare only the three release dates: they are the
// behaviour under test. The other columns a refresh rewrites (title,
// artwork, genres, ids) come verbatim from `detail_with_poster()`, and the
// placement, `added_at` and `last_search_at` a refresh never touches, so
// they are deliberately left out.
fn release_dates(movie: &Movie) -> ReleaseDates {
    (
        movie.in_cinemas_at,
        movie.digital_release_at,
        movie.physical_release_at,
    )
}

async fn is_candidate(storage: &Storage, movie_id: i64) -> bool {
    storage
        .movies()
        .list_art_backfill_candidates()
        .await
        .expect("candidates")
        .iter()
        .any(|movie| movie.id == movie_id)
}

#[tokio::test]
async fn candidates_are_only_the_poster_less_rows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let poster_less = seed_movie(&storage, 1, None, root, profile).await;
    let with_poster = seed_movie(
        &storage,
        2,
        url::Url::parse("https://image.tmdb.org/have.jpg").ok(),
        root,
        profile,
    )
    .await;

    let candidates = storage
        .movies()
        .list_art_backfill_candidates()
        .await
        .expect("candidates");
    let ids: Vec<i64> = candidates.iter().map(|movie| movie.id).collect();
    assert_eq!(
        vec![poster_less.id],
        ids,
        "only the poster-less row is a candidate; the row with art is excluded",
    );
    assert!(
        !ids.contains(&with_poster.id),
        "a row that already has art is never a candidate",
    );
}

#[tokio::test]
async fn backfill_refreshes_and_stamps_on_provider_success() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let movie = seed_movie(&storage, MOVIE_TMDB, None, root, profile).await;
    let provider = FakeMetadataProvider::new().with_movie(
        TmdbId::try_from(MOVIE_TMDB).expect("tmdb"),
        detail_with_poster(),
    );

    let metrics = backfill_once(&storage, &provider, at(9_000)).await;

    assert_eq!(1, metrics.refreshed, "the candidate was refreshed");
    assert!(
        !is_candidate(&storage, movie.id).await,
        "a refreshed + stamped movie leaves the candidate set",
    );
}

#[tokio::test]
async fn a_backfill_refresh_writes_the_original_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let movie = seed_movie(&storage, MOVIE_TMDB, None, root, profile).await;
    let provider = FakeMetadataProvider::new().with_movie(
        TmdbId::try_from(MOVIE_TMDB).expect("tmdb"),
        detail_with_poster(),
    );

    backfill_once(&storage, &provider, at(9_000)).await;

    assert_eq!(
        LanguageCode::parse("en"),
        stored_movie(&storage, movie.id).await.original_language,
        "the backfill refresh stores the provider detail's original language",
    );
}

#[tokio::test]
async fn backfill_stamps_terminally_on_provider_not_found() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let movie = seed_movie(&storage, MOVIE_TMDB, None, root, profile).await;
    // A provider that knows no movies → get_movie is NotFound.
    let provider = FakeMetadataProvider::new();

    let metrics = backfill_once(&storage, &provider, at(9_000)).await;

    assert_eq!(
        1, metrics.stamped_not_found,
        "a not-found is stamped, not errored"
    );
    assert_eq!(0, metrics.errored);
    assert!(
        !is_candidate(&storage, movie.id).await,
        "a terminally-not-found movie is stamped and leaves the candidate set",
    );
}

#[tokio::test]
async fn backfill_does_not_stamp_on_transport_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, profile) = fixtures(&storage).await;
    let movie = seed_movie(&storage, MOVIE_TMDB, None, root, profile).await;
    let provider = rate_limited_metadata();

    let metrics = backfill_once(&storage, &provider, at(9_000)).await;

    assert_eq!(1, metrics.errored, "a transport error is counted");
    assert_eq!(0, metrics.refreshed);
    assert_eq!(0, metrics.stamped_not_found);
    assert!(
        is_candidate(&storage, movie.id).await,
        "a transport-errored movie is left a candidate to retry",
    );
}

// A wanted movie's stored dates are only as fresh as its last refresh: the
// tick re-dates a monitored, file-less movie even when it already has art.
#[tokio::test]
async fn backfill_re_dates_a_never_refreshed_wanted_movie_and_opens_its_release_gate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = fixtures(&storage).await;
    let now = at(10_000_000);
    let in_cinemas = now - SignedDuration::from_hours(24 * 30);
    let digital = now - SignedDuration::from_hours(24);
    let movie = seed_movie_with_art(&storage, MOVIE_TMDB, None, true, placement).await;
    assert!(
        !movie.release_dates().is_open(now),
        "precondition: with no release date known, the gate is shut",
    );
    let provider = FakeMetadataProvider::new().with_movie(
        tmdb(MOVIE_TMDB),
        detail_with_dates(Some(in_cinemas), Some(digital)),
    );

    backfill_once(&storage, &provider, now).await;

    let stored = stored_movie(&storage, movie.id).await;
    assert_eq!(
        (Some(in_cinemas), Some(digital), None),
        release_dates(&stored),
        "the dates TMDB announced after the add are stored",
    );
    assert!(
        stored.release_dates().is_open(now),
        "the stored cinema date opens the release gate",
    );
}

#[tokio::test]
async fn backfill_re_dates_a_wanted_movie_whose_last_refresh_is_stale() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = fixtures(&storage).await;
    let now = at(10_000_000);
    let in_cinemas = now - SignedDuration::from_hours(24 * 30);
    let digital = now + SignedDuration::from_hours(24 * 40);
    let movie = seed_movie_with_art(&storage, MOVIE_TMDB, Some(in_cinemas), true, placement).await;
    storage
        .movies()
        .mark_metadata_refreshed(movie.id, now - SignedDuration::from_hours(24 * 2))
        .await
        .expect("stamp an old refresh");
    let provider = FakeMetadataProvider::new().with_movie(
        tmdb(MOVIE_TMDB),
        detail_with_dates(Some(in_cinemas), Some(digital)),
    );

    backfill_once(&storage, &provider, now).await;

    assert_eq!(
        (Some(in_cinemas), Some(digital), None),
        release_dates(&stored_movie(&storage, movie.id).await),
        "a movie last refreshed two days ago picks up its newly announced date",
    );
}

#[tokio::test]
async fn backfill_keeps_the_old_dates_of_a_failed_refresh_and_carries_on() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = fixtures(&storage).await;
    let now = at(10_000_000);
    let in_cinemas = now - SignedDuration::from_hours(24 * 30);
    let digital = now - SignedDuration::from_hours(24);
    let failing = seed_movie_with_art(&storage, 1, Some(in_cinemas), true, placement).await;
    let refreshed = seed_movie_with_art(&storage, 2, Some(in_cinemas), true, placement).await;
    let provider = fails_for(
        tmdb(1),
        FakeMetadataProvider::new()
            .with_movie(tmdb(2), detail_with_dates(Some(in_cinemas), Some(digital))),
    );

    let metrics = backfill_once(&storage, &provider, now).await;

    assert_eq!(
        BackfillMetrics {
            changed: BTreeSet::from([refreshed.id]),
            considered: 2,
            refreshed: 1,
            stamped_not_found: 0,
            errored: 1,
        },
        metrics,
        "one refresh failed, the next one in the same tick still ran",
    );
    assert_eq!(
        (Some(in_cinemas), None, None),
        release_dates(&stored_movie(&storage, failing.id).await),
        "a failed refresh leaves the stored dates as they were",
    );
    assert_eq!(
        (Some(in_cinemas), Some(digital), None),
        release_dates(&stored_movie(&storage, refreshed.id).await),
        "the movie after the failure is still re-dated",
    );
}

#[tokio::test]
async fn backfill_puts_a_failed_stale_refresh_behind_the_queue_for_a_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = fixtures(&storage).await;
    let now = at(10_000_000);
    let in_cinemas = now - SignedDuration::from_hours(24 * 30);
    let digital = now - SignedDuration::from_hours(24);
    let movie = seed_movie_with_art(&storage, MOVIE_TMDB, Some(in_cinemas), true, placement).await;
    let failing = fails_for(tmdb(MOVIE_TMDB), FakeMetadataProvider::new());
    let serving = FakeMetadataProvider::new().with_movie(
        tmdb(MOVIE_TMDB),
        detail_with_dates(Some(in_cinemas), Some(digital)),
    );

    let failed = backfill_once(&storage, &failing, now).await;
    let within_a_day = backfill_once(&storage, &serving, now + SignedDuration::from_hours(1)).await;
    let after_a_day = backfill_once(
        &storage,
        &serving,
        now + SignedDuration::from_hours(24) + SignedDuration::from_secs(1),
    )
    .await;

    assert_eq!(
        [
            BackfillMetrics {
                changed: BTreeSet::new(),
                considered: 1,
                refreshed: 0,
                stamped_not_found: 0,
                errored: 1,
            },
            BackfillMetrics::default(),
            BackfillMetrics {
                changed: BTreeSet::from([movie.id]),
                considered: 1,
                refreshed: 1,
                stamped_not_found: 0,
                errored: 0,
            },
        ],
        [failed, within_a_day, after_a_day],
        "a failed stale refresh is not retried for a day, then retried once stale again",
    );
    assert_eq!(
        (Some(in_cinemas), Some(digital), None),
        release_dates(&stored_movie(&storage, movie.id).await),
        "the retry after a day stores the new digital date",
    );
}

#[tokio::test]
async fn backfill_leaves_unwanted_and_recently_refreshed_movies_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let placement = fixtures(&storage).await;
    let now = at(10_000_000);
    let in_cinemas = now - SignedDuration::from_hours(24 * 30);
    let fresh = seed_movie_with_art(&storage, 1, Some(in_cinemas), true, placement).await;
    storage
        .movies()
        .mark_metadata_refreshed(fresh.id, now - SignedDuration::from_hours(1))
        .await
        .expect("stamp a recent refresh");
    let with_file = seed_movie_with_art(&storage, 2, Some(in_cinemas), true, placement).await;
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            with_file.id,
            "/movies/two.mkv".to_owned(),
            1,
            QualityTier::WebDl1080p,
            at(3),
        ))
        .await
        .expect("movie file");
    let unmonitored = seed_movie_with_art(&storage, 3, Some(in_cinemas), false, placement).await;
    let new_dates = detail_with_dates(Some(in_cinemas), Some(now - SignedDuration::from_hours(24)));
    let provider = FakeMetadataProvider::new()
        .with_movie(tmdb(1), new_dates.clone())
        .with_movie(tmdb(2), new_dates.clone())
        .with_movie(tmdb(3), new_dates);

    let metrics = backfill_once(&storage, &provider, now).await;

    assert_eq!(
        BackfillMetrics::default(),
        metrics,
        "a freshly refreshed, a file-backed and an unmonitored movie are not candidates",
    );
    // Only the digital date is compared: it is the one field the served
    // detail would change, so an untouched digital date shows the movie was
    // not refreshed.
    let mut digital_dates = Vec::new();
    for movie in [&fresh, &with_file, &unmonitored] {
        digital_dates.push(stored_movie(&storage, movie.id).await.digital_release_at);
    }
    assert_eq!(
        vec![None, None, None],
        digital_dates,
        "none of them was re-dated",
    );
}
