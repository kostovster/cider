use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use std::num::{NonZeroU32, NonZeroUsize};

use cider_common::base_url::BaseUrl;
use cider_core::{
    CastMember, ImdbId, MovieDetail, SeriesDetail, SeriesExternalId, SeriesStatus, Sex, TmdbId,
    TvdbId,
};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::test_util;
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil};
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{
    MOVIE_CACHE_CAPACITY, TmdbConfig, TmdbProvider, parse_datetime, parse_datetime_date, parse_year,
};
use crate::{Freshness, MetadataError, MovieMetadataProviderCore, SeriesMetadataProviderCore};

const IMDB_ID: &str = "tt0137523";
// Fixed https image CDN base. `image_url` only string-builds the artwork URL
// (never fetched), so it is independent of the wiremock server; an https base
// keeps the `https_only` boundary check satisfied for normal artwork.
const IMAGE_BASE: &str = "https://img.test/";

fn provider_for(server: &MockServer) -> TmdbProvider {
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, image)
        .with_region("US".to_owned());
    TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider builds")
}

fn search_body() -> serde_json::Value {
    serde_json::json!({
        "page": 1,
        "results": [
            {
                "id": 550,
                "title": "Fight Club",
                "release_date": "1999-10-15",
                "overview": "An insomniac office worker...",
                "poster_path": "/poster.jpg"
            },
            {
                "id": 551,
                "title": "Untitled",
                "release_date": "",
                "overview": "",
                "poster_path": null
            }
        ]
    })
}

fn movie_body() -> serde_json::Value {
    serde_json::json!({
        "id": 550,
        "title": "Fight Club",
        "original_title": "Fight Club",
        "release_date": "1999-10-15",
        "runtime": 139,
        "imdb_id": "tt0137523",
        "overview": "An insomniac office worker...",
        "original_language": "en",
        "genres": [{ "id": 18, "name": "Drama" }, { "id": 53, "name": "Thriller" }],
        "poster_path": "/poster.jpg",
        "backdrop_path": "/backdrop.jpg",
        "videos": {
            "results": [
                { "key": "trailer1", "site": "YouTube", "type": "Trailer", "official": true },
                { "key": "teaser1", "site": "YouTube", "type": "Teaser", "official": true }
            ]
        },
        "credits": {
            "cast": [
                { "name": "Edward Norton", "order": 1 },
                { "name": "Brad Pitt", "order": 0 }
            ]
        },
        "release_dates": {
            "results": [
                {
                    "iso_3166_1": "GB",
                    "release_dates": [
                        { "type": 3, "release_date": "1999-11-12T00:00:00.000Z" }
                    ]
                },
                {
                    "iso_3166_1": "US",
                    "release_dates": [
                        { "type": 3, "release_date": "1999-10-15T00:00:00.000Z", "certification": "R" },
                        { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" },
                        { "type": 5, "release_date": "2000-06-06T00:00:00.000Z" }
                    ]
                }
            ]
        }
    })
}

async fn movie_detail_from(body: serde_json::Value) -> MovieDetail {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(550_i64).expect("id");
    provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("get_movie succeeds")
}

fn day(year: i16, month: i8, day: i8) -> Option<Timestamp> {
    civil::Date::new(year, month, day)
        .and_then(|date| date.to_zoned(TimeZone::UTC))
        .map(|date| date.timestamp())
        .ok()
}

fn fight_club_detail() -> MovieDetail {
    MovieDetail {
        title: "Fight Club".to_owned(),
        original_title: Some("Fight Club".to_owned()),
        year: Some(1999),
        runtime_minutes: Some(139),
        imdb_id: Some(ImdbId::try_from(IMDB_ID).expect("imdb")),
        overview: Some("An insomniac office worker...".to_owned()),
        genres: vec!["Drama".to_owned(), "Thriller".to_owned()],
        in_cinemas_at: day(1999, 10, 15),
        digital_release_at: day(2000, 4, 11),
        physical_release_at: day(2000, 6, 6),
        poster_url: Url::parse(&format!("{IMAGE_BASE}original/poster.jpg")).ok(),
        backdrop_url: Url::parse(&format!("{IMAGE_BASE}original/backdrop.jpg")).ok(),
        language: Some("en".to_owned()),
        trailer_key: Some("trailer1".to_owned()),
        cast: vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
        certification: Some("R".to_owned()),
    }
}

fn seconds(at: Option<Timestamp>) -> Option<i64> {
    at.map(Timestamp::as_second)
}

#[test]
fn a_bare_date_reads_as_its_midnight_utc() {
    assert_eq!(
        [
            Some(939_945_600),
            Some(915_494_400),
            Some(1_796_688_000),
            Some(-62_198_755_200),
            Some(939_945_600),
            None,
            None,
            None,
            None,
        ],
        [
            "1999-10-15",
            "1999-1-5",
            "+2026-12-08",
            "-0001-01-01",
            " 1999-10-15",
            "9999-12-31",
            "",
            "2026-02-30",
            "2026-12-08T00:00:00Z",
        ]
        .map(|raw| seconds(parse_datetime_date(Some(raw)))),
    );
}

#[test]
fn a_release_year_is_read_from_a_bare_date() {
    assert_eq!(
        [Some(1999), Some(1999), Some(9999), Some(0), None, None],
        [
            "1999-10-15",
            "1999-1-5",
            "9999-12-31",
            "0000-01-01",
            "-0001-01-01",
            ""
        ]
        .map(|raw| parse_year(Some(raw))),
    );
}

#[test]
fn a_release_date_reads_as_rfc3339_or_a_bare_date() {
    assert_eq!(
        [
            Some(939_945_600),
            Some(939_945_600),
            Some(939_945_600),
            Some(939_945_600),
            None,
            None,
        ],
        [
            "1999-10-15T00:00:00.000Z",
            "1999-10-15",
            "1999-10-15T02:00:00+02:00",
            "1999-10-15T00:00:00+0000",
            "9999-12-31",
            "soon",
        ]
        .map(|raw| seconds(parse_datetime(raw))),
    );
}

#[tokio::test]
async fn search_maps_candidates_and_resolves_poster_urls() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .and(query_param("api_key", "test-key"))
        .and(query_param("query", "fight club"))
        .and(query_param("year", "1999"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let candidates = provider
        .search_movie("fight club", Some(1999))
        .await
        .expect("search succeeds");
    assert_eq!(2, candidates.len());
    assert_eq!(550, candidates[0].tmdb_id.get());
    assert_eq!("Fight Club", candidates[0].title);
    assert_eq!(Some(1999), candidates[0].year);
    assert_eq!(
        Some("An insomniac office worker...".to_owned()),
        candidates[0].overview
    );
    assert_eq!(
        format!("{IMAGE_BASE}original/poster.jpg"),
        candidates[0]
            .poster_url
            .as_ref()
            .expect("poster url")
            .to_string()
    );
    // Empty strings collapse to None; absent poster yields no URL.
    assert_eq!(None, candidates[1].year);
    assert_eq!(None, candidates[1].overview);
    assert_eq!(None, candidates[1].poster_url);
}

#[tokio::test]
async fn request_url_puts_the_api_key_first() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .mount(&server)
        .await;
    provider_for(&server)
        .search_movie("fight club", Some(1999))
        .await
        .expect("search succeeds");
    let received = server.received_requests().await.expect("recorded requests");
    assert_eq!(
        vec![Some("api_key=test-key&query=fight+club&year=1999")],
        received
            .iter()
            .map(|request| request.url.query())
            .collect::<Vec<_>>(),
        "the api key leads the query, before the search's own parameters",
    );
}

#[tokio::test]
async fn search_empty_results_is_ok_empty_vec() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "page": 1, "results": [] })),
        )
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let candidates = provider
        .search_movie("no such film", None)
        .await
        .expect("search succeeds");
    assert!(candidates.is_empty());
}

#[tokio::test]
async fn image_url_builds_https_url_from_relative_path() {
    let server = MockServer::start().await;
    let provider = provider_for(&server);
    let url = provider
        .image_url(Some("/poster.jpg"))
        .expect("relative path yields a url");
    assert_eq!("https", url.scheme());
    assert_eq!(format!("{IMAGE_BASE}original/poster.jpg"), url.to_string());
}

#[tokio::test]
async fn image_url_rejects_absolute_http_path_hijack() {
    let server = MockServer::start().await;
    let provider = provider_for(&server);
    // An absolute path replaces the https base under `Url::join`; the
    // resulting non-https URL must be rejected, not stored.
    assert_eq!(
        None,
        provider.image_url(Some("http://evil.example.com/x.jpg"))
    );
}

#[tokio::test]
async fn get_movie_clamps_oversized_title() {
    let server = MockServer::start().await;
    let mut body = movie_body();
    let overlong = "é".repeat(crate::util::MAX_TITLE_LEN + 50);
    body["title"] = serde_json::json!(overlong);
    body["original_title"] = serde_json::json!(overlong);
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(550_i64).expect("id");
    let detail = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("get_movie succeeds");
    assert!(detail.title.chars().count() <= crate::util::MAX_TITLE_LEN);
    assert!(
        detail
            .original_title
            .expect("original title present")
            .chars()
            .count()
            <= crate::util::MAX_TITLE_LEN
    );
}

#[tokio::test]
async fn get_movie_clamps_oversized_overview_and_caps_genres() {
    let server = MockServer::start().await;
    let mut body = movie_body();
    let overlong = "é".repeat(crate::util::MAX_OVERVIEW_LEN + 50);
    body["overview"] = serde_json::json!(overlong);
    let genres: Vec<serde_json::Value> = (0..crate::util::MAX_GENRES + 25)
        .map(|index| serde_json::json!({ "id": index, "name": format!("genre-{index}") }))
        .collect();
    body["genres"] = serde_json::json!(genres);
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(550_i64).expect("id");
    let detail = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("get_movie succeeds");
    assert!(
        detail.overview.expect("overview present").chars().count() <= crate::util::MAX_OVERVIEW_LEN
    );
    assert!(detail.genres.len() <= crate::util::MAX_GENRES);
}

#[tokio::test]
async fn get_movie_fills_region_release_dates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .and(query_param(
            "append_to_response",
            "release_dates,videos,credits",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(550_i64).expect("id");
    let detail = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("get_movie succeeds");
    assert_eq!("Fight Club", detail.title);
    assert_eq!(Some("trailer1".to_owned()), detail.trailer_key);
    assert_eq!(
        vec!["Brad Pitt".to_owned(), "Edward Norton".to_owned()],
        detail.cast
    );
    assert_eq!(Some("R".to_owned()), detail.certification);
    assert_eq!(Some(139), detail.runtime_minutes);
    assert_eq!(
        Some(ImdbId::try_from(IMDB_ID).expect("imdb")),
        detail.imdb_id
    );
    assert_eq!(
        vec!["Drama".to_owned(), "Thriller".to_owned()],
        detail.genres
    );
    assert_eq!(Some("en".to_owned()), detail.language);
    // US block is selected, not GB.
    assert_eq!(
        Some("1999-10-15T00:00:00Z".parse::<Timestamp>().unwrap()),
        detail.in_cinemas_at
    );
    assert_eq!(
        Some("2000-04-11T00:00:00Z".parse::<Timestamp>().unwrap()),
        detail.digital_release_at
    );
    assert_eq!(
        Some("2000-06-06T00:00:00Z".parse::<Timestamp>().unwrap()),
        detail.physical_release_at
    );
    assert_eq!(
        1999,
        detail.in_cinemas_at.unwrap().to_zoned(TimeZone::UTC).year()
    );
}

#[tokio::test]
async fn get_movie_without_a_region_entry_takes_the_primary_release_date_as_the_cinema_date() {
    // A foreign film TMDB lists only for GB: the configured US region has no
    // entry, so the top-level primary release date stands in as the cinema
    // date (the GB theatrical date is a different day, so it cannot pass).
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "GB",
            "release_dates": [{ "type": 3, "release_date": "1999-11-12T00:00:00.000Z" }]
        }]
    });
    assert_eq!(
        MovieDetail {
            in_cinemas_at: day(1999, 10, 15),
            digital_release_at: None,
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "with no entry for the region, the primary release date is the cinema date",
    );
}

#[tokio::test]
async fn get_movie_without_release_dates_takes_the_primary_release_date_as_the_cinema_date() {
    let mut body = movie_body();
    body.as_object_mut()
        .expect("the detail body is an object")
        .remove("release_dates");
    assert_eq!(
        MovieDetail {
            in_cinemas_at: day(1999, 10, 15),
            digital_release_at: None,
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "with no release-dates block, the primary release date is the cinema date",
    );
}

#[tokio::test]
async fn get_movie_keeps_the_region_entry_over_the_primary_release_date() {
    let mut body = movie_body();
    body["release_date"] = serde_json::json!("1999-09-21");
    assert_eq!(
        fight_club_detail(),
        movie_detail_from(body).await,
        "the configured region's own dates win over the primary release date",
    );
}

#[tokio::test]
async fn get_movie_with_a_premiere_only_region_takes_the_primary_release_date_as_cinema_date() {
    // A foreign film that only premiered at a US festival: the US entry
    // exists but carries no cinema, digital or physical date, so the primary
    // release date stands in as the cinema date. The entry's rating is kept.
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [
                { "type": 1, "release_date": "1999-09-21T00:00:00.000Z", "certification": "R" }
            ]
        }]
    });
    assert_eq!(
        MovieDetail {
            in_cinemas_at: day(1999, 10, 15),
            digital_release_at: None,
            physical_release_at: None,
            certification: Some("R".to_owned()),
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a region entry with no usable date falls back to the primary release date",
    );
}

#[tokio::test]
async fn get_movie_takes_a_limited_release_before_the_wide_one_as_the_cinema_date() {
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [
                { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" },
                { "type": 2, "release_date": "1999-09-24T00:00:00.000Z" },
                { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" }
            ]
        }]
    });
    assert_eq!(
        MovieDetail {
            in_cinemas_at: day(1999, 9, 24),
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "the earlier of the limited and the wide theatrical date is the cinema date",
    );
}

#[tokio::test]
async fn get_movie_keeps_the_wide_release_when_the_limited_one_comes_later() {
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [
                { "type": 2, "release_date": "1999-11-01T00:00:00.000Z" },
                { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" }
            ]
        }]
    });
    assert_eq!(
        MovieDetail {
            digital_release_at: None,
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a limited release after the wide one never moves the cinema date later",
    );
}

#[tokio::test]
async fn get_movie_with_a_tv_only_region_takes_the_primary_release_date_as_cinema_date() {
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [{ "type": 6, "release_date": "1999-12-01T00:00:00.000Z" }]
        }]
    });
    assert_eq!(
        MovieDetail {
            in_cinemas_at: day(1999, 10, 15),
            digital_release_at: None,
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a film shown only on TV opens on the primary release date",
    );
}

#[tokio::test]
async fn get_movie_keeps_a_region_entry_that_carries_only_a_digital_date() {
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [{ "type": 4, "release_date": "2000-04-11T00:00:00.000Z" }]
        }]
    });
    assert_eq!(
        MovieDetail {
            in_cinemas_at: None,
            digital_release_at: day(2000, 4, 11),
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a region entry carrying any availability date wins, with no primary-date fill-in",
    );
}

#[tokio::test]
async fn get_movie_keeps_the_earliest_date_of_each_release_type() {
    let mut body = movie_body();
    body["release_dates"] = serde_json::json!({
        "results": [{
            "iso_3166_1": "US",
            "release_dates": [
                { "type": 3, "release_date": "1999-10-15T00:00:00.000Z" },
                { "type": 3, "release_date": "2000-02-01T00:00:00.000Z" },
                { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" },
                { "type": 4, "release_date": "2001-09-01T00:00:00.000Z" },
                { "type": 5, "release_date": "2000-06-06T00:00:00.000Z" },
                { "type": 5, "release_date": "2002-01-01T00:00:00.000Z" }
            ]
        }]
    });
    assert_eq!(
        MovieDetail {
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a re-release listed after the first release of its type never moves the date later",
    );
}

#[tokio::test]
async fn get_movie_without_any_release_date_leaves_every_availability_date_empty() {
    let mut body = movie_body();
    body["release_date"] = serde_json::json!("");
    body.as_object_mut()
        .expect("the detail body is an object")
        .remove("release_dates");
    assert_eq!(
        MovieDetail {
            year: None,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            certification: None,
            ..fight_club_detail()
        },
        movie_detail_from(body).await,
        "a film with no date anywhere stays undated, so its gates fail closed",
    );
}

#[tokio::test]
async fn get_movie_caches_and_hits_upstream_once() {
    let server = MockServer::start().await;
    // `.expect(1)` is the cache assertion: a second `get_movie` for the
    // same id must be served from cache, never reaching the upstream.
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(550_i64).expect("id");
    let first = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("first fetch");
    let second = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("cache hit");
    assert_eq!(first, second);
}

#[tokio::test]
async fn an_evicted_movie_is_fetched_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/551"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(1)
        .mount(&server)
        .await;
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, Url::parse(IMAGE_BASE).expect("image url"));
    let limiter = PerHostBucket::new(BucketConfig {
        capacity: NonZeroU32::new(40).expect("nonzero"),
        refill_period: Duration::from_secs(1),
    });
    let provider =
        TmdbProvider::assemble(config, limiter, test_util::fast_retry(3), NonZeroUsize::MIN)
            .expect("provider builds");
    let first = TmdbId::try_from(550_i64).expect("id");
    provider
        .get_movie(first, Freshness::Cached)
        .await
        .expect("first fetch");
    provider
        .get_movie(TmdbId::try_from(551_i64).expect("id"), Freshness::Cached)
        .await
        .expect("second movie takes the one slot");
    provider
        .get_movie(first, Freshness::Cached)
        .await
        .expect("evicted, fetched again");
}

#[tokio::test]
async fn get_movie_refetches_after_ttl_expiry() {
    let server = MockServer::start().await;
    // Zero TTL: every call is stale, so both reach the upstream.
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(2)
        .mount(&server)
        .await;
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, image)
        .with_cache_ttl(Duration::ZERO);
    let provider =
        TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
    let id = TmdbId::try_from(550_i64).expect("id");
    provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("first fetch");
    provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect("second fetch (stale)");
}

#[tokio::test]
async fn tmdb_retry_after_a_5xx_takes_a_new_rate_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .mount(&server)
        .await;
    let limiter = test_util::unrefilled_bucket(NonZeroU32::new(2).expect("nonzero"));
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base.clone(), Url::parse(IMAGE_BASE).expect("image url"));
    let provider = TmdbProvider::assemble(
        config,
        limiter.clone(),
        test_util::fast_retry(3),
        MOVIE_CACHE_CAPACITY,
    )
    .expect("provider builds");
    provider
        .get_movie(TmdbId::try_from(550_i64).expect("id"), Freshness::Cached)
        .await
        .expect("the retry succeeds");
    assert!(
        !test_util::has_a_token_left(&limiter, base.host()).await,
        "the first attempt and its retry each took one of the two tokens"
    );
}

#[tokio::test]
async fn get_movie_by_imdb_resolves_then_fetches_detail() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{IMDB_ID}")))
        .and(query_param("external_source", "imdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [{ "id": 550 }],
            "tv_results": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");
    let detail = provider
        .get_movie_by_imdb(&imdb)
        .await
        .expect("lookup succeeds")
        .expect("movie found");
    assert_eq!("Fight Club", detail.title);
}

#[tokio::test]
async fn get_movie_by_imdb_empty_results_is_ok_none() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{IMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": []
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");
    let result = provider
        .get_movie_by_imdb(&imdb)
        .await
        .expect("lookup succeeds");
    assert_eq!(None, result);
}

#[tokio::test]
async fn find_movie_lists_the_movie_an_imdb_id_names() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{IMDB_ID}")))
        .and(query_param("external_source", "imdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [{
                "id": 550,
                "title": "Fight Club",
                "release_date": "1999-10-15",
                "overview": "",
                "poster_path": null
            }],
            "tv_results": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let imdb = ImdbId::try_from(IMDB_ID).expect("imdb id");

    let found = provider.find_movie(&imdb).await.expect("lookup succeeds");

    assert_eq!(
        Some((
            TmdbId::try_from(550_u32).expect("tmdb id"),
            "Fight Club".to_owned(),
            Some(1999)
        )),
        found.map(|movie| (movie.tmdb_id, movie.title, movie.year)),
        "the find lists the movie by its tmdb id, title and year with no detail fetch",
    );
}

#[tokio::test]
async fn unauthorized_maps_to_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "status_code": 7,
            "status_message": "Invalid API key"
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("401 must error");
    assert!(
        matches!(err, MetadataError::AuthFailed { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn too_many_requests_maps_to_rate_limited() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("429 must error");
    assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
}

#[tokio::test]
async fn not_found_maps_to_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/999999"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "status_code": 34,
            "status_message": "The resource you requested could not be found."
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TmdbId::try_from(999_999_i64).expect("id");
    let err = provider
        .get_movie(id, Freshness::Cached)
        .await
        .expect_err("404 must error");
    assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
}

#[tokio::test]
async fn server_error_retries_then_fails_unreachable() {
    let server = MockServer::start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_resp = Arc::clone(&counter);
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(move |_req: &Request| {
            counter_resp.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(500)
        })
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("persistent 500 must error");
    assert!(
        matches!(err, MetadataError::Unreachable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        3,
        counter.load(Ordering::SeqCst),
        "the fast retry allows 3 attempts"
    );
}

#[tokio::test]
async fn malformed_body_maps_to_malformed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "page": 1,
            "results": [{ "id": 550 }]
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("missing title must error");
    assert!(
        matches!(err, MetadataError::Malformed { .. }),
        "got {err:?}"
    );
    assert_eq!(
        "metadata provider returned malformed data: search page: missing field `title`",
        err.to_string(),
    );
}

#[tokio::test]
async fn a_body_that_is_no_json_maps_to_unreachable_and_is_not_asked_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>busy</html>"))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("a page in place of the answer must error");
    assert!(
        matches!(err, MetadataError::Unreachable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        "metadata provider unreachable: decode: expected value at line 1 column 1",
        err.to_string(),
    );
}

#[test]
fn empty_api_key_is_rejected() {
    let err = TmdbConfig::new("   ".to_owned()).expect_err("blank key rejected");
    assert!(
        matches!(err, MetadataError::AuthFailed { .. }),
        "got {err:?}"
    );
}

#[test]
fn config_debug_redacts_the_api_key() {
    let config = TmdbConfig::new("topsecret".to_owned()).expect("config");
    let rendered = format!("{config:?}");
    assert!(
        rendered.starts_with(r#"TmdbConfig { api_key: "<redacted>", region: "US", "#),
        "the key must print redacted: {rendered}",
    );
    assert!(
        !rendered.contains("topsecret"),
        "Debug must not leak the key: {rendered}",
    );
}

// If the client followed the redirect — as the default `Limited` policy does — the api_key query param would be replayed to the redirect target and the call would *succeed*.
#[tokio::test]
async fn redirect_is_not_followed_and_does_not_leak_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/redirect-target"))
        .expect(1)
        .mount(&server)
        .await;
    // If the redirect were followed, this would serve a successful body
    // (and receive the replayed api_key).
    Mock::given(method("GET"))
        .and(path("/redirect-target"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .expect(0)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_movie("anything", None)
        .await
        .expect_err("a redirect must not be followed; the call fails closed");
    assert!(
        matches!(err, MetadataError::Unreachable { .. }),
        "an unfollowed 3xx surfaces as a non-success upstream error, got {err:?}",
    );
}

#[tokio::test]
#[ignore = "hits the live TMDB API; needs TMDB_API_KEY"]
async fn live_tmdb_smoke() {
    let key = std::env::var("TMDB_API_KEY").expect("TMDB_API_KEY set for live smoke");
    let config = TmdbConfig::new(key).expect("config");
    let provider = TmdbProvider::create(config).expect("provider");
    let candidates = provider
        .search_movie("Fight Club", Some(1999))
        .await
        .expect("live search");
    assert!(!candidates.is_empty(), "live search returned no candidates");
    let detail = provider
        .get_movie(candidates[0].tmdb_id, Freshness::Cached)
        .await
        .expect("live get_movie");
    assert!(!detail.title.is_empty());
}

const TV_TMDB_ID: i64 = 1396;
const TV_TVDB_ID: i64 = 81_189;

fn tv_search_body() -> serde_json::Value {
    serde_json::json!({
        "page": 1,
        "results": [
            {
                "id": TV_TMDB_ID,
                "name": "Breaking Bad",
                "original_name": "Breaking Bad",
                "first_air_date": "2008-01-20",
                "overview": "A chemistry teacher...",
                "poster_path": "/poster.jpg"
            },
            {
                "id": 273_181,
                "name": "Untitled",
                "first_air_date": "",
                "overview": "",
                "poster_path": null
            }
        ]
    })
}

fn tv_detail_body() -> serde_json::Value {
    serde_json::json!({
        "id": TV_TMDB_ID,
        "name": "Breaking Bad",
        "original_name": "Breaking Bad",
        "original_language": "en",
        "first_air_date": "2008-01-20",
        "overview": "A chemistry teacher...",
        "status": "Ended",
        "genres": [{ "id": 18, "name": "Drama" }, { "id": 80, "name": "Crime" }],
        "networks": [{ "id": 174, "name": "AMC" }],
        "poster_path": "/poster.jpg",
        "backdrop_path": "/backdrop.jpg",
        "seasons": [{ "season_number": 1 }],
        "external_ids": { "imdb_id": "tt0903747", "tvdb_id": TV_TVDB_ID },
        "videos": {
            "results": [
                { "key": "bbtrailer", "site": "YouTube", "type": "Trailer", "official": true }
            ]
        },
        "content_ratings": {
            "results": [
                { "iso_3166_1": "GB", "rating": "18" },
                { "iso_3166_1": "US", "rating": "TV-MA" }
            ]
        },
        "aggregate_credits": {
            "cast": [
                { "name": "Aaron Paul", "order": 1 },
                { "name": "Bryan Cranston", "order": 0 }
            ]
        }
    })
}

fn find_tv_body() -> serde_json::Value {
    serde_json::json!({
        "movie_results": [],
        "tv_results": [{
            "id": TV_TMDB_ID,
            "name": "Breaking Bad",
            "first_air_date": "2008-01-20",
            "overview": "A chemistry teacher...",
            "poster_path": "/poster.jpg"
        }]
    })
}

#[tokio::test]
async fn find_series_lists_the_series_another_catalogue_names() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/3/find/tt0903747"))
        .and(query_param("external_source", "imdb_id"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "movie_results": [], "tv_results": [] })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let tvdb = SeriesExternalId::Tvdb(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"));
    let imdb = SeriesExternalId::Imdb(ImdbId::try_from("tt0903747").expect("imdb id"));

    let found = (
        provider.find_series(&tvdb).await.expect("tvdb find"),
        provider.find_series(&imdb).await.expect("imdb find"),
    );

    assert_eq!(
        (
            Some((
                "Breaking Bad".to_owned(),
                Some(2008),
                Some(TmdbId::try_from(TV_TMDB_ID).expect("tmdb id")),
            )),
            None,
        ),
        (
            found
                .0
                .map(|series| (series.title, series.year, series.tmdb_id)),
            found.1,
        ),
        "a tvdb id lists its series and an imdb id TMDB links to none lists nothing",
    );
}

#[tokio::test]
async fn search_tv_maps_candidates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .and(query_param("query", "breaking bad"))
        .and(query_param("first_air_date_year", "2008"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let candidates = provider
        .search_series("breaking bad", Some(2008))
        .await
        .expect("search succeeds");
    assert_eq!(2, candidates.len());
    assert_eq!(
        TmdbId::try_from(TV_TMDB_ID).expect("id"),
        candidates[0].tmdb_id.expect("tmdb id"),
    );
    assert_eq!("Breaking Bad", candidates[0].title);
    assert_eq!(Some(2008), candidates[0].year);
    assert!(candidates[0].poster_url.is_some());
    // Empty/absent fields collapse to None on the second row.
    assert_eq!(None, candidates[1].year);
    assert_eq!(None, candidates[1].overview);
    assert_eq!(None, candidates[1].poster_url);
}

#[tokio::test]
async fn search_tv_empty_results_is_ok_empty_vec() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "page": 1, "results": [] })),
        )
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let candidates = provider
        .search_series("no such show", None)
        .await
        .expect("search succeeds");
    assert!(candidates.is_empty());
}

#[tokio::test]
async fn get_series_full_resolves_tvdb_then_maps_detail() {
    let server = MockServer::start().await;
    // The tvdb id is first resolved to a tmdb id via /find, then the tv
    // record is fetched.
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .and(query_param(
            "append_to_response",
            "external_ids,videos,content_ratings,aggregate_credits",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
        .expect(1)
        .mount(&server)
        .await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let detail = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("get_series_full succeeds")
        .detail;
    assert_eq!("Breaking Bad", detail.title);
    assert_eq!(Some("bbtrailer".to_owned()), detail.trailer_key);
    assert_eq!(
        vec!["Bryan Cranston".to_owned(), "Aaron Paul".to_owned()],
        detail.cast
    );
    assert_eq!(Some("TV-MA".to_owned()), detail.certification);
    assert_eq!(SeriesStatus::Ended, detail.status);
    assert_eq!(vec!["Drama".to_owned(), "Crime".to_owned()], detail.genres);
    assert_eq!(Some("AMC".to_owned()), detail.network);
    // The originating tvdb id and the resolved tmdb id are both recorded.
    assert_eq!(Some(id), detail.tvdb_id);
    assert_eq!(
        TmdbId::try_from(TV_TMDB_ID).expect("id"),
        detail.tmdb_id.expect("tmdb id"),
    );
    assert_eq!(
        Some(ImdbId::try_from("tt0903747").expect("imdb")),
        detail.imdb_id
    );
    assert!(detail.poster_url.is_some());
    assert!(detail.backdrop_url.is_some());
}

async fn tv_detail_with<F>(edit: F) -> SeriesDetail
where
    F: FnOnce(&mut serde_json::Value),
{
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .mount(&server)
        .await;
    let mut body = tv_detail_body();
    edit(&mut body);
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    provider_for(&server)
        .get_series_full(
            TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
            Freshness::Cached,
        )
        .await
        .expect("get_series_full succeeds")
        .detail
}

#[tokio::test]
async fn tv_detail_decodes_the_original_language() {
    let detail = tv_detail_with(|body| body["original_language"] = "ko".into()).await;

    assert_eq!(
        Some("ko".to_owned()),
        detail.original_language,
        "the tv record's original_language reaches the series detail as sent",
    );
}

#[tokio::test]
async fn tv_detail_without_an_original_language_is_none() {
    let absent = tv_detail_with(|body| {
        body.as_object_mut()
            .expect("fixture is an object")
            .remove("original_language");
    })
    .await;
    let empty = tv_detail_with(|body| body["original_language"] = "".into()).await;

    assert_eq!(
        (None, None),
        (absent.original_language, empty.original_language),
        "an absent or empty original_language maps to an unknown one",
    );
}

#[tokio::test]
async fn resolve_tvdb_from_tmdb_reads_only_the_external_ids_record() {
    let server = MockServer::start().await;
    // Only the series' external_ids record is served: the resolution reads
    // the TVDB cross-ref there, never the full tv record and its credits.
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/external_ids")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": TV_TMDB_ID,
            "imdb_id": "tt0903747",
            "tvdb_id": TV_TVDB_ID
        })))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
    let resolved = provider
        .resolve_tvdb_from_tmdb(tmdb_id)
        .await
        .expect("resolve succeeds");
    assert_eq!(
        Some(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id")),
        resolved,
    );
}

#[tokio::test]
async fn resolve_tvdb_from_tmdb_returns_none_without_a_cross_ref() {
    let server = MockServer::start().await;
    // No tvdb cross-ref: TMDB renders an absent one as 0.
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/external_ids")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": TV_TMDB_ID,
            "imdb_id": "tt0903747",
            "tvdb_id": 0
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
    let resolved = provider
        .resolve_tvdb_from_tmdb(tmdb_id)
        .await
        .expect("resolve succeeds");
    assert_eq!(None, resolved, "a zero cross-ref means no tvdb id");
}

#[tokio::test]
async fn trending_movies_maps_candidates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/trending/movie/week"))
        .and(query_param("api_key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let candidates = provider.trending_movies().await.expect("trending succeeds");
    assert_eq!(2, candidates.len());
    assert_eq!(550, candidates[0].tmdb_id.get());
    assert_eq!("Fight Club", candidates[0].title);
}

#[tokio::test]
async fn trending_movies_caches_and_hits_upstream_once() {
    let server = MockServer::start().await;
    // `.expect(1)` is the cache assertion: the second call is served from the
    // in-process trending cache, never reaching the upstream.
    Mock::given(method("GET"))
        .and(path("/3/trending/movie/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let first = provider.trending_movies().await.expect("first fetch");
    let second = provider.trending_movies().await.expect("cache hit");
    assert_eq!(first, second);
}

#[tokio::test]
async fn trending_movies_refetches_after_ttl_expiry() {
    let server = MockServer::start().await;
    // Zero TTL: every call is stale, so both reach the upstream.
    Mock::given(method("GET"))
        .and(path("/3/trending/movie/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_body()))
        .expect(2)
        .mount(&server)
        .await;
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, image)
        .with_trending_cache_ttl(Duration::ZERO);
    let provider =
        TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
    provider.trending_movies().await.expect("first fetch");
    provider
        .trending_movies()
        .await
        .expect("second fetch (stale)");
}

#[tokio::test]
async fn trending_tv_candidates_maps_and_caches() {
    let server = MockServer::start().await;
    // The series-trending source: TMDB-TV trending, mapped to candidates that
    // carry the tmdb id (the tvdb resolution happens in the series service).
    Mock::given(method("GET"))
        .and(path("/3/trending/tv/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_search_body()))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let first = provider
        .trending_tv_candidates()
        .await
        .expect("trending tv succeeds");
    assert_eq!(2, first.len());
    assert_eq!(
        TmdbId::try_from(TV_TMDB_ID).expect("id"),
        first[0].tmdb_id.expect("tmdb id"),
    );
    // The second call is served from cache.
    let second = provider.trending_tv_candidates().await.expect("cache hit");
    assert_eq!(first, second);
}

fn movie_credits_body() -> serde_json::Value {
    let actor = |order: u32, name: &str, gender: Option<u8>, character: &str| {
        serde_json::json!({
            "adult": false,
            "gender": gender,
            "id": 9_000 + order,
            "known_for_department": "Acting",
            "name": name,
            "original_name": name,
            "popularity": 1.5,
            "profile_path": null,
            "cast_id": order + 4,
            "character": character,
            "credit_id": format!("60f0c0de00000000000000{order:02}"),
            "order": order
        })
    };
    serde_json::json!({
        "id": 550,
        "cast": [
            actor(2, "Robin Vale", Some(0), "Dock Worker"),
            actor(0, "Iris Holm", Some(1), "Clara Finch / The Keeper"),
            actor(4, "Sam Orrin", None, "Radio Voice (voice)"),
            actor(3, "Alex Thorne", Some(3), "Wren"),
            actor(1, "Tomas Reed", Some(2), "Captain Moss")
        ],
        "crew": []
    })
}

fn series_credits_body() -> serde_json::Value {
    let actor = |order: u32, name: &str, gender: u8, roles: &[(&str, u32)]| {
        let total: u32 = roles.iter().map(|(_, episodes)| episodes).sum();
        let roles: Vec<serde_json::Value> = roles
            .iter()
            .map(|(character, episodes)| {
                serde_json::json!({
                    "credit_id": "60f0c0de0000000000000000",
                    "character": character,
                    "episode_count": episodes
                })
            })
            .collect();
        serde_json::json!({
            "adult": false,
            "gender": gender,
            "id": 9_100 + order,
            "known_for_department": "Acting",
            "name": name,
            "original_name": name,
            "popularity": 1.5,
            "profile_path": null,
            "roles": roles,
            "total_episode_count": total,
            "order": order
        })
    };
    serde_json::json!({
        "cast": [
            actor(1, "Tomas Reed", 2, &[("Young Moss", 2), ("Captain Moss", 18), ("Moss's Twin", 1)]),
            actor(0, "Iris Holm", 1, &[("Clara Finch", 6), ("The Keeper", 6)]),
            actor(2, "Robin Vale", 0, &[])
        ],
        "crew": [],
        "id": TV_TMDB_ID
    })
}

fn character(name: &str, sex: Option<Sex>) -> CastMember {
    CastMember {
        name: name.to_owned(),
        sex,
    }
}

async fn serve_tv_find(server: &MockServer, answer: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_film_s_characters_come_with_man_or_woman_in_billing_order() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/550/credits"))
        .and(query_param("api_key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_credits_body()))
        .mount(&server)
        .await;
    let cast = provider_for(&server)
        .movie_cast(TmdbId::try_from(550_i64).expect("id"))
        .await
        .expect("the credits read");
    assert_eq!(
        vec![
            character("Clara Finch / The Keeper", Some(Sex::Woman)),
            character("Captain Moss", Some(Sex::Man)),
            character("Dock Worker", None),
            character("Wren", None),
            character("Radio Voice (voice)", None),
        ],
        cast,
    );
}

#[tokio::test]
async fn a_series_role_is_the_one_played_most() {
    let server = MockServer::start().await;
    serve_tv_find(&server, find_tv_body()).await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/aggregate_credits")))
        .and(query_param("api_key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(series_credits_body()))
        .mount(&server)
        .await;
    let cast = provider_for(&server)
        .series_cast(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"))
        .await
        .expect("the credits read");
    assert_eq!(
        vec![
            character("Clara Finch", Some(Sex::Woman)),
            character("Captain Moss", Some(Sex::Man)),
        ],
        cast,
        "of two roles played as often the first listed counts, and an actor without a role none",
    );
}

#[tokio::test]
async fn an_unknown_title_has_no_cast() {
    // The server knows no movie, so its credits answer 404 as TMDB's do.
    let server = MockServer::start().await;
    serve_tv_find(
        &server,
        serde_json::json!({ "movie_results": [], "tv_results": [] }),
    )
    .await;
    let provider = provider_for(&server);
    let movie = provider
        .movie_cast(TmdbId::try_from(550_i64).expect("id"))
        .await
        .expect("an unknown movie is no error");
    let series = provider
        .series_cast(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"))
        .await
        .expect("an unknown series is no error");
    assert_eq!((Vec::new(), Vec::new()), (movie, series));
}

#[tokio::test]
async fn a_cast_tmdb_does_not_answer_is_an_error_and_not_an_empty_one() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let movie = provider
        .movie_cast(TmdbId::try_from(550_i64).expect("id"))
        .await
        .expect_err("a refused movie read errors");
    let series = provider
        .series_cast(TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"))
        .await
        .expect_err("a refused series read errors");
    assert!(matches!(movie, MetadataError::RateLimited), "got {movie:?}");
    assert!(
        matches!(series, MetadataError::RateLimited),
        "got {series:?}"
    );
}

#[tokio::test]
async fn resolve_tvdb_from_tmdb_unknown_id_is_ok_none() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "status_message": "not found"
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let tmdb_id = TmdbId::try_from(TV_TMDB_ID).expect("tmdb id");
    let resolved = provider
        .resolve_tvdb_from_tmdb(tmdb_id)
        .await
        .expect("an unknown tmdb id is Ok(None), not an error");
    assert_eq!(None, resolved);
}

#[tokio::test]
async fn unknown_tv_status_maps_to_malformed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .mount(&server)
        .await;
    let mut body = tv_detail_body();
    body["status"] = serde_json::json!("Rumored");
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let err = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect_err("unknown status must error");
    assert!(
        matches!(err, MetadataError::Malformed { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn get_series_full_maps_the_episodes_of_its_seasons() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "season_number": 1,
            "episodes": [
                { "season_number": 1, "episode_number": 1, "name": "Pilot",
                  "air_date": "2008-01-20", "overview": "..." },
                { "season_number": 1, "episode_number": 2, "name": "Cat's in the Bag...",
                  "air_date": null, "overview": "" }
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let episodes = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("get_series_full succeeds")
        .episodes;
    assert_eq!(2, episodes.len());
    assert_eq!(1, episodes[0].season_number);
    assert_eq!(1, episodes[0].episode_number);
    assert_eq!(Some("Pilot".to_owned()), episodes[0].title);
    assert!(episodes[0].aired_at.is_some());
    assert_eq!(None, episodes[1].aired_at);
    assert_eq!(None, episodes[1].overview);
}

#[tokio::test]
async fn get_series_full_composes_detail_and_episodes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "season_number": 1,
            "episodes": [
                { "season_number": 1, "episode_number": 1, "name": "Pilot",
                  "air_date": "2008-01-20", "overview": "..." }
            ]
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let full = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("full series");
    assert_eq!(
        ("Breaking Bad".to_owned(), vec![Some("Pilot".to_owned())]),
        (
            full.detail.title,
            full.episodes
                .into_iter()
                .map(|episode| episode.title)
                .collect(),
        ),
        "the full series is the detail and the episodes",
    );
}

fn season_answer(number: u16, episodes: u16) -> ResponseTemplate {
    let episodes: Vec<serde_json::Value> = (1..=episodes)
        .map(|episode| serde_json::json!({ "season_number": number, "episode_number": episode }))
        .collect();
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "season_number": number,
        "episodes": episodes
    }))
}

async fn serve_season(server: &MockServer, number: u16, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/season/{number}")))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn serve_series_of(server: &MockServer, seasons: &[u16]) {
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_body_of(seasons)))
        .mount(server)
        .await;
}

fn tv_body_of(seasons: &[u16]) -> serde_json::Value {
    let mut body = tv_detail_body();
    body["seasons"] = seasons
        .iter()
        .map(|number| serde_json::json!({ "season_number": number }))
        .collect();
    body
}

#[tokio::test]
async fn get_series_full_lists_episodes_in_season_order_whichever_season_answers_first() {
    let server = MockServer::start().await;
    serve_series_of(&server, &[1, 2]).await;
    let late = season_answer(1, 2).set_delay(Duration::from_millis(100));
    serve_season(&server, 1, late).await;
    serve_season(&server, 2, season_answer(2, 1)).await;

    let full = provider_for(&server)
        .get_series_full(
            TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
            Freshness::Cached,
        )
        .await
        .expect("full series");

    assert_eq!(
        vec![(1, 1), (1, 2), (2, 1)],
        full.episodes
            .iter()
            .map(|episode| (episode.season_number, episode.episode_number))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn get_series_full_fails_with_the_error_of_its_first_failed_season() {
    let server = MockServer::start().await;
    serve_series_of(&server, &[1, 2, 3]).await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    let late = ResponseTemplate::new(401).set_delay(Duration::from_millis(100));
    serve_season(&server, 2, late).await;
    serve_season(&server, 3, ResponseTemplate::new(404)).await;

    let err = provider_for(&server)
        .get_series_full(
            TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
            Freshness::Cached,
        )
        .await
        .expect_err("a season that cannot be read fails the series");

    assert!(
        matches!(err, MetadataError::AuthFailed { .. }),
        "season 2's refusal is the answer, not season 3's: {err:?}"
    );
}

#[tokio::test]
async fn get_series_full_asks_for_each_record_once() {
    let server = MockServer::start().await;
    serve_series_of(&server, &[1, 2]).await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    serve_season(&server, 2, season_answer(2, 1)).await;

    provider_for(&server)
        .get_series_full(
            TvdbId::try_from(TV_TVDB_ID).expect("tvdb id"),
            Freshness::Cached,
        )
        .await
        .expect("full series");

    let mut asked = asked_paths(&server).await;
    asked.sort_unstable();
    assert_eq!(
        vec![
            "/3/find/81189",
            "/3/tv/1396",
            "/3/tv/1396/season/1",
            "/3/tv/1396/season/2",
        ],
        asked,
    );
}

#[tokio::test]
async fn get_series_full_sees_a_new_season_once_its_episodes_expired() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_body_of(&[1])))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    serve_series_of(&server, &[1, 2]).await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    serve_season(&server, 2, season_answer(2, 1)).await;
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig {
        tv_episodes_cache_ttl: Duration::ZERO,
        ..TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
    };
    let provider =
        TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");

    let mut seasons = Vec::new();
    for _read in 0..2 {
        let full = provider
            .get_series_full(id, Freshness::Cached)
            .await
            .expect("full series");
        seasons.push(full.season_numbers().into_iter().collect::<Vec<_>>());
    }

    assert_eq!(
        vec![vec![1], vec![1, 2]],
        seasons,
        "a cached detail hides no season TMDB lists since",
    );
    assert_eq!(
        1,
        asked_paths(&server)
            .await
            .iter()
            .filter(|asked| asked.starts_with("/3/find/"))
            .count(),
        "a cached series is not resolved again",
    );
}

#[tokio::test]
async fn get_series_full_reads_eight_seasons_at_once() {
    let server = MockServer::start().await;
    let seasons: Vec<u16> = (1..=10).collect();
    serve_series_of(&server, &seasons).await;
    let withheld = season_answer(1, 1).set_delay(Duration::from_mins(1));
    serve_season(&server, 1, withheld).await;
    for number in 2..=10 {
        serve_season(&server, number, season_answer(number, 1)).await;
    }
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");

    let asked = tokio::select! {
        read = provider.get_series_full(id, Freshness::Cached) => {
            panic!("the read waits for its first season: {read:?}")
        }
        asked = tokio::time::timeout(Duration::from_secs(10), seasons_asked(&server, 8)) => {
            asked.expect("the seasons after the first are asked for while it is awaited")
        }
    };

    assert_eq!((1..=8).collect::<Vec<u16>>(), asked);
}

async fn asked_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

// The seasons asked for, once they are at least `count`.
async fn seasons_asked(server: &MockServer, count: usize) -> Vec<u16> {
    let prefix = format!("/3/tv/{TV_TMDB_ID}/season/");
    loop {
        let mut asked: Vec<u16> = asked_paths(server)
            .await
            .iter()
            .filter_map(|path| path.strip_prefix(&prefix))
            .map(|number| number.parse().expect("a season number"))
            .collect();
        if count <= asked.len() {
            asked.sort_unstable();
            break asked;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn get_series_full_unknown_tvdb_id_maps_to_not_found() {
    let server = MockServer::start().await;
    // The find lookup returns no tv match → NotFound.
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": []
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let err = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect_err("no tv match errors");
    assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
}

#[tokio::test]
async fn get_series_full_caches_and_hits_upstream_once() {
    let server = MockServer::start().await;
    // Find, tv and the season are each expected exactly once; the second
    // read of the same tvdb id is served from cache.
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}/season/1")))
        .respond_with(season_answer(1, 1))
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    let first = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("first fetch");
    let second = provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("cache hit");
    assert_eq!(first, second);
}

#[tokio::test]
async fn get_series_full_refetches_after_ttl_expiry() {
    let server = MockServer::start().await;
    // Zero TV TTL: both calls reach upstream (find + tv each twice).
    Mock::given(method("GET"))
        .and(path(format!("/3/find/{TV_TVDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(find_tv_body()))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/tv/{TV_TMDB_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tv_detail_body()))
        .expect(2)
        .mount(&server)
        .await;
    serve_season(&server, 1, season_answer(1, 1)).await;
    let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
    let image = Url::parse(IMAGE_BASE).expect("image url");
    let config = TmdbConfig::new("test-key".to_owned())
        .expect("config")
        .with_base_urls(base, image)
        .with_tv_cache_ttl(Duration::ZERO);
    let provider =
        TmdbProvider::create_with_retry(config, test_util::fast_retry(3)).expect("provider");
    let id = TvdbId::try_from(TV_TVDB_ID).expect("tvdb id");
    provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("first fetch");
    provider
        .get_series_full(id, Freshness::Cached)
        .await
        .expect("second fetch (stale)");
}

#[tokio::test]
async fn search_tv_unauthorized_maps_to_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_series("anything", None)
        .await
        .expect_err("401 must error");
    assert!(
        matches!(err, MetadataError::AuthFailed { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
async fn search_tv_too_many_requests_maps_to_rate_limited() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_series("anything", None)
        .await
        .expect_err("429 must error");
    assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
}

#[tokio::test]
async fn search_tv_server_error_retries_then_unreachable() {
    let server = MockServer::start().await;
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_resp = Arc::clone(&counter);
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(move |_req: &Request| {
            counter_resp.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(500)
        })
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_series("anything", None)
        .await
        .expect_err("persistent 500 must error");
    assert!(
        matches!(err, MetadataError::Unreachable { .. }),
        "got {err:?}"
    );
    assert_eq!(
        3,
        counter.load(Ordering::SeqCst),
        "the fast retry allows 3 attempts"
    );
}

#[tokio::test]
async fn search_tv_malformed_body_maps_to_malformed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/tv"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "page": 1,
            "results": [{ "id": 1396 }]
        })))
        .mount(&server)
        .await;
    let provider = provider_for(&server);
    let err = provider
        .search_series("anything", None)
        .await
        .expect_err("missing name must error");
    assert!(
        matches!(err, MetadataError::Malformed { .. }),
        "got {err:?}"
    );
}

#[tokio::test]
#[ignore = "hits the live TMDB API; needs TMDB_API_KEY"]
async fn live_tmdb_tv_smoke() {
    let key = std::env::var("TMDB_API_KEY").expect("TMDB_API_KEY set for live smoke");
    let config = TmdbConfig::new(key).expect("config");
    let provider = TmdbProvider::create(config).expect("provider");
    let candidates = provider
        .search_series("Breaking Bad", Some(2008))
        .await
        .expect("live tv search");
    assert!(
        !candidates.is_empty(),
        "live tv search returned no candidates"
    );
}

async fn echoed_auth_failure() -> MetadataError {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(|request: &Request| {
            ResponseTemplate::new(401).set_body_string(format!(
                r#"{{"status_code":7,"status_message":"Invalid API key: You must be granted a valid key.","request":"{}"}}"#,
                request.url
            ))
        })
        .mount(&server)
        .await;
    provider_for(&server)
        .search_movie("anything", None)
        .await
        .expect_err("401 must error")
}

#[tokio::test]
async fn an_auth_failure_strikes_the_echoed_api_key() {
    let err = echoed_auth_failure().await;
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains("test-key"),
        "the api key must be struck from the error: {rendered}"
    );
}

#[tokio::test]
async fn an_auth_failure_keeps_tmdbs_own_message() {
    let err = echoed_auth_failure().await;
    let rendered = format!("{err} {err:?}");
    assert!(
        rendered.contains("Invalid API key: You must be granted a valid key."),
        "TMDB's own reason stays: {rendered}"
    );
}
