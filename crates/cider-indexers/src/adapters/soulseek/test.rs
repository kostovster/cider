use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cider_common::base_url::BaseUrl;
use cider_core::IndexerCategory;
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::test_util;
use serde_json::Value;
use wiremock::http::Method;
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::{
    PollWindow, SEARCH_RATE_CAPACITY, SearchTiming, SoulseekConfig, SoulseekIndexer, parse,
};
use crate::error::IndexerError;
use crate::indexer::{Indexer, IndexerId};
use crate::release::Release;
use crate::request::SearchRequest;
use crate::trackers::test_support::{CLIENT_HEADERS, received};

const SEARCH_CREATED: &str =
    r#"{"id":"11111111-2222-3333-4444-555555555555","isComplete":false,"responses":[]}"#;
const INCOMPLETE_BODY: &str = r#"{"id":"x","isComplete":false,"responses":[]}"#;
const COMPLETE_BODY: &str = r#"{"id":"x","isComplete":true,"responses":[{"username":"peer","hasFreeUploadSlot":true,"uploadSpeed":500000,"queueLength":2,"files":[{"filename":"a\\b\\01.flac","size":1000},{"filename":"a\\b\\02.mp3","size":2000}]}]}"#;
const SETTLED_EMPTY_BODY: &str = r#"{"id":"x","isComplete":true,"responses":[]}"#;
const ONE_FILE_INCOMPLETE_BODY: &str = r#"{"id":"x","isComplete":false,"responses":[{"username":"peer","hasFreeUploadSlot":true,"uploadSpeed":500000,"queueLength":2,"files":[{"filename":"a\\b\\01.flac","size":1000}]}]}"#;

const POLL_PATH: &str = r"^/api/v0/searches/.+$";

fn indexer_for(server: &MockServer, poll: Duration, ceiling: Duration) -> SoulseekIndexer {
    timed_indexer(
        server,
        SearchTiming {
            poll_interval: poll,
            ceiling,
            ..SearchTiming::ADR
        },
    )
}

// A search queued behind two busy ones waits about one ceiling for its
// slot, far past the grace, so its poll window is cut short.
fn clamped_timing() -> SearchTiming {
    SearchTiming {
        poll_interval: Duration::from_millis(5),
        ceiling: Duration::from_millis(300),
        turn_wait_grace: Duration::from_millis(50),
        wind_down: Duration::from_millis(50),
    }
}

// What a poll of `body` parses to, stamped with the ingest time the answer
// carries, since `published_at` is the time of the parse.
fn parsed(body: &str, answered: &[Release]) -> Vec<Release> {
    let ingested = answered
        .first()
        .map(|release| release.published_at)
        .expect("the answer holds a release");
    parse::releases(body)
        .expect("the fixture body parses")
        .into_iter()
        .map(|release| Release {
            published_at: ingested,
            ..release
        })
        .collect()
}

fn timed_indexer(server: &MockServer, timing: SearchTiming) -> SoulseekIndexer {
    indexer_under(BaseUrl::parse(&server.uri()).expect("base url"), timing)
}

fn indexer_under(base_url: BaseUrl, timing: SearchTiming) -> SoulseekIndexer {
    let mut categories = BTreeSet::new();
    categories.insert(IndexerCategory::MusicLossless);
    categories.insert(IndexerCategory::MusicMP3);
    let config = SoulseekConfig {
        id: IndexerId::new(1),
        name: "slskd".to_owned(),
        base_url,
        api_key: Some("secret".to_owned()),
        categories,
        timeout: None,
        egress: test_util::open_egress(),
    };
    SoulseekIndexer::new_with_timing(config, timing).expect("adapter builds")
}

fn search_request() -> SearchRequest {
    let mut categories = BTreeSet::new();
    categories.insert(IndexerCategory::MusicLossless);
    SearchRequest {
        query: "artist album".to_owned(),
        categories,
        limit: None,
        tv: None,
    }
}

fn busy_request() -> SearchRequest {
    SearchRequest {
        query: "busy".to_owned(),
        ..search_request()
    }
}

// slskd as two busy searches and a third queued behind them see it: the
// busy ones never settle and answer each poll slowly, the queued one reads
// `queued_polls` in turn, its last answer repeating.
#[derive(Clone)]
struct BusySlskd {
    queued_polls: &'static [&'static str],
    queries: Arc<Mutex<HashMap<String, String>>>,
    polls: Arc<Mutex<HashMap<String, usize>>>,
}

impl BusySlskd {
    fn answering(queued_polls: &'static [&'static str]) -> Self {
        Self {
            queued_polls,
            queries: Arc::default(),
            polls: Arc::default(),
        }
    }
}

impl Respond for BusySlskd {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if request.method == Method::POST {
            let body: Value =
                serde_json::from_slice(&request.body).expect("the initiate body is JSON");
            self.queries
                .lock()
                .expect("the queries lock is not poisoned")
                .insert(
                    body["id"]
                        .as_str()
                        .expect("the initiate body names its search id")
                        .to_owned(),
                    body["searchText"]
                        .as_str()
                        .expect("the initiate body carries its search text")
                        .to_owned(),
                );
            return ResponseTemplate::new(201).set_body_string(SEARCH_CREATED);
        }
        let id = request
            .url
            .path_segments()
            .and_then(Iterator::last)
            .expect("the request path ends in the search id")
            .to_owned();
        if request.method == Method::DELETE {
            return ResponseTemplate::new(200);
        }
        let busy = self
            .queries
            .lock()
            .expect("the queries lock is not poisoned")
            .get(&id)
            .map(String::as_str)
            == Some("busy");
        let poll = *self
            .polls
            .lock()
            .expect("the polls lock is not poisoned")
            .entry(id)
            .and_modify(|count| *count += 1)
            .or_insert(1);
        if busy {
            ResponseTemplate::new(200)
                .set_body_string(INCOMPLETE_BODY)
                .set_delay(Duration::from_millis(100))
        } else {
            let answer = self
                .queued_polls
                .get(poll - 1)
                .or_else(|| self.queued_polls.last())
                .expect("the queued search has an answer to read");
            ResponseTemplate::new(200).set_body_string(*answer)
        }
    }
}

#[tokio::test]
async fn search_runs_initiate_poll_delete_lifecycle() {
    // POST initiate → first poll (incomplete) → second poll (complete) →
    // DELETE cleanup. The DELETE `.expect(1)` (verified on drop) fails the
    // test if cleanup is skipped.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
    let releases = indexer
        .search(search_request())
        .await
        .expect("search succeeds")
        .releases;
    assert_eq!(2, releases.len());
    server.verify().await;
}

#[tokio::test]
async fn a_search_reads_a_number_out_of_range_as_not_stated() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "isComplete": true,
                "responses": [
                    {"username": "odd", "uploadSpeed": -1, "queueLength": -1, "files": [
                        {"filename": r"a\b\01.flac", "size": -1, "bitRate": -1, "sampleRate": -1, "bitDepth": -1}
                    ]},
                    {"username": "plain", "files": [{"filename": r"a\b\01.flac", "size": 1000}]}
                ]
            })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let found = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50))
        .search(search_request())
        .await
        .map(|answer| {
            answer
                .releases
                .into_iter()
                .map(|row| (row.download_url.to_string(), row.size_bytes))
                .collect::<Vec<_>>()
        });

    assert!(
        found.as_ref().is_ok_and(|rows| *rows
            == [
                ("slsk://odd/a%5Cb%5C01%2Eflac".to_owned(), 0),
                ("slsk://plain/a%5Cb%5C01%2Eflac".to_owned(), 1000),
            ]),
        "both peers' files are offered, the odd one's with no size: {found:?}",
    );
    server.verify().await;
}

#[tokio::test]
async fn every_call_joins_under_the_base_urls_sub_path() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/slskd/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/slskd/api/v0/searches/[0-9a-f-]+$"))
        .and(query_param("includeResponses", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/slskd/api/v0/searches/[0-9a-f-]+$"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/slskd/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(application(
            "Connected, LoggedIn",
            true,
            true,
        )))
        .expect(1)
        .mount(&server)
        .await;
    let indexer = indexer_under(
        BaseUrl::parse(&format!("{}/slskd", server.uri())).expect("base url"),
        SearchTiming {
            poll_interval: Duration::from_millis(5),
            ceiling: Duration::from_secs(5),
            ..SearchTiming::ADR
        },
    );

    let answer = indexer.search(search_request()).await.expect("search");
    indexer.health().await.expect("health");

    assert_eq!(2, answer.releases.len(), "the sub-path search answered");
    server.verify().await;
}

#[tokio::test]
async fn every_slskd_call_carries_its_exact_url_and_the_api_key_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(COMPLETE_BODY))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(application(
            "Connected, LoggedIn",
            true,
            true,
        )))
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));

    indexer
        .search(search_request())
        .await
        .expect("the search answers");
    indexer.health().await.expect("the probe answers");

    let sent = received(&server).await;
    let id = sent
        .get(1)
        .and_then(|poll| poll.split('/').nth(4))
        .and_then(|segment| segment.split('?').next())
        .expect("the poll names the search id")
        .to_owned();
    let body = format!(r#"{{"id":"{id}","searchText":"artist album"}}"#);
    let headers = format!("x-api-key: secret; {CLIENT_HEADERS}");
    assert_eq!(
        vec![
            format!(
                "POST /api/v0/searches [x-api-key: secret; content-type: application/json; {CLIENT_HEADERS}; content-length: {}] {body}",
                body.len()
            ),
            format!("GET /api/v0/searches/{id}?includeResponses=true [{headers}] "),
            format!("DELETE /api/v0/searches/{id} [{headers}] "),
            format!("GET /api/v0/application [{headers}] "),
        ],
        sent,
    );
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/api/v0/moved"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/moved"))
        .respond_with(ResponseTemplate::new(200).set_body_json(application(
            "Connected, LoggedIn",
            true,
            true,
        )))
        .expect(0)
        .mount(&server)
        .await;

    let err = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50))
        .health()
        .await
        .expect_err("a redirect, even within slskd's origin, is not followed");

    assert!(
        matches!(err, IndexerError::Unreachable { .. }),
        "got {err:?}"
    );
    server.verify().await;
}

#[tokio::test]
async fn search_stops_at_ceiling_and_still_deletes() {
    // slskd never reports the search complete. The client-side ceiling must
    // end the poll loop (the outer timeout would trip and fail the test if
    // the ceiling were missing), and the DELETE must still fire.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
    let releases = tokio::time::timeout(Duration::from_secs(5), indexer.search(search_request()))
        .await
        .expect("search must not hang past the ceiling")
        .expect("search returns Ok on ceiling breach")
        .releases;
    assert!(
        releases.is_empty(),
        "no responses were ever returned, so no releases"
    );
    server.verify().await;
}

#[tokio::test]
async fn a_search_queued_behind_two_others_still_polls_until_it_settles() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(BusySlskd::answering(&[INCOMPLETE_BODY, COMPLETE_BODY]))
        .mount(&server)
        .await;
    let indexer = indexer_for(
        &server,
        Duration::from_millis(5),
        Duration::from_millis(300),
    );

    let (first, second, queued) = tokio::join!(
        indexer.search(busy_request()),
        indexer.search(busy_request()),
        indexer.search(search_request()),
    );

    assert_eq!(
        (0, 0, 2),
        (
            first.expect("first busy search").releases.len(),
            second.expect("second busy search").releases.len(),
            queued.expect("queued search").releases.len(),
        ),
        "the search that waited for a slot still polls until slskd settles it",
    );
}

#[tokio::test]
async fn a_search_that_waited_for_its_slot_returns_its_last_poll() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(BusySlskd::answering(&[ONE_FILE_INCOMPLETE_BODY]))
        .mount(&server)
        .await;
    let indexer = timed_indexer(&server, clamped_timing());

    let (_first, _second, queued) = tokio::join!(
        indexer.search(busy_request()),
        indexer.search(busy_request()),
        indexer.search(search_request()),
    );

    let answered = queued.expect("the queued search answers").releases;
    assert_eq!(
        parsed(ONE_FILE_INCOMPLETE_BODY, &answered),
        answered,
        "the peer file the queued search's last poll held is returned",
    );
}

#[tokio::test]
async fn a_search_its_slot_wait_left_unanswered_times_out_instead_of_answering_empty() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(BusySlskd::answering(&[INCOMPLETE_BODY]))
        .mount(&server)
        .await;
    let indexer = timed_indexer(&server, clamped_timing());

    let (_first, _second, queued) = tokio::join!(
        indexer.search(busy_request()),
        indexer.search(busy_request()),
        indexer.search(search_request()),
    );

    let err = queued.expect_err("an unanswered search is a failure, not an empty answer");
    assert!(
        matches!(&err, IndexerError::TurnTimedOut),
        "the search waited out its turn, got {err}",
    );
}

#[tokio::test]
async fn a_settled_empty_search_its_slot_wait_cut_short_answers_empty() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(BusySlskd::answering(&[SETTLED_EMPTY_BODY]))
        .mount(&server)
        .await;
    let indexer = timed_indexer(&server, clamped_timing());

    let (_first, _second, queued) = tokio::join!(
        indexer.search(busy_request()),
        indexer.search(busy_request()),
        indexer.search(search_request()),
    );

    assert_eq!(
        Vec::<Release>::new(),
        queued.expect("a search slskd settled answers").releases,
        "slskd finished the search and found nothing, so the answer is empty",
    );
}

#[test]
fn a_search_that_did_not_wait_polls_a_full_ceiling() {
    let called = Instant::now();
    let window = SearchTiming::ADR.poll_window(called, called);
    assert_eq!(
        (called + Duration::from_mins(1), false),
        (window.ends, window.cut_short),
    );
}

#[test]
fn a_wait_inside_the_grace_still_polls_a_full_ceiling() {
    let called = Instant::now();
    let permitted = called + Duration::from_secs(5);
    let window = SearchTiming::ADR.poll_window(called, permitted);
    assert_eq!(
        (permitted + Duration::from_mins(1), false),
        (window.ends, window.cut_short),
    );
}

// A picker search holds a slot until its 28 s cut, so a loop search queued
// behind two of them still polls a whole ceiling from its turn.
#[test]
fn a_search_queued_behind_two_picker_searches_polls_a_full_ceiling() {
    let called = Instant::now();
    let permitted = called + Duration::from_secs(28);
    let window = SearchTiming::ADR.poll_window(called, permitted);
    assert_eq!(
        (permitted + Duration::from_mins(1), false),
        (window.ends, window.cut_short),
    );
}

#[test]
fn a_wait_past_the_grace_cuts_the_window_to_end_inside_the_request_timeout() {
    let called = Instant::now();
    let window = SearchTiming::ADR.poll_window(called, called + Duration::from_secs(40));
    assert_eq!(
        (called + Duration::from_secs(90), true),
        (window.ends, window.cut_short),
    );
    assert_eq!(
        called + SearchTiming::ADR.request_timeout(),
        window.ends + SearchTiming::ADR.wind_down,
        "the window leaves the wind-down inside the request timeout",
    );
}

#[test]
fn an_unsettled_empty_poll_after_a_cut_short_wait_is_a_timeout() {
    let window = PollWindow {
        ends: Instant::now(),
        cut_short: true,
    };
    let err = window
        .releases(INCOMPLETE_BODY)
        .expect_err("an unanswered search is a failure");
    assert!(
        matches!(&err, IndexerError::TurnTimedOut),
        "the search waited out its turn, got {err}",
    );
}

#[test]
fn a_settled_empty_poll_after_a_cut_short_wait_answers_empty() {
    let window = PollWindow {
        ends: Instant::now(),
        cut_short: true,
    };
    assert_eq!(
        Vec::<Release>::new(),
        window
            .releases(SETTLED_EMPTY_BODY)
            .expect("a settled search answers"),
    );
}

#[test]
fn releases_polled_after_a_cut_short_wait_are_the_answer() {
    let window = PollWindow {
        ends: Instant::now(),
        cut_short: true,
    };
    let answered = window
        .releases(ONE_FILE_INCOMPLETE_BODY)
        .expect("a poll holding releases answers");
    assert_eq!(parsed(ONE_FILE_INCOMPLETE_BODY, &answered), answered);
}

#[test]
fn an_unsettled_empty_poll_after_a_full_ceiling_answers_empty() {
    let window = PollWindow {
        ends: Instant::now(),
        cut_short: false,
    };
    assert_eq!(
        Vec::<Release>::new(),
        window
            .releases(INCOMPLETE_BODY)
            .expect("a search that polled its full ceiling answers"),
    );
}

#[tokio::test]
async fn concurrency_semaphore_caps_in_flight_searches_at_two() {
    // The Semaphore is the concurrency cap (= 2). Two permits
    // acquire; the third must fail while both are held.
    let server = MockServer::start().await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
    let first = indexer
        .concurrency
        .clone()
        .try_acquire_owned()
        .expect("permit 1");
    let second = indexer
        .concurrency
        .clone()
        .try_acquire_owned()
        .expect("permit 2");
    assert!(
        indexer.concurrency.try_acquire().is_err(),
        "a third concurrent search must be refused",
    );
    drop(first);
    drop(second);
}

#[tokio::test]
async fn search_rate_bucket_blocks_beyond_capacity() {
    // Proves the 30-searches/220s cap: draining a full
    // window of tokens leaves the next acquire blocking until the window
    // closes (220s away, so a 20ms probe cannot pass).
    let limiter = PerHostBucket::new(BucketConfig {
        capacity: SEARCH_RATE_CAPACITY,
        refill_period: Duration::from_secs(super::SEARCH_RATE_PERIOD_SECS),
    });
    for _ in 0..SEARCH_RATE_CAPACITY.get() {
        limiter.acquire("slskd.example").await;
    }
    let blocked =
        tokio::time::timeout(Duration::from_millis(20), limiter.acquire("slskd.example")).await;
    assert!(
        blocked.is_err(),
        "acquire beyond the search-rate capacity should block",
    );
}

// slskd 0.26's application state, cut to its `version` and `server` objects.
fn application(state: &str, connected: bool, logged_in: bool) -> Value {
    serde_json::json!({
        "version": {"full": "0.26.2.0"},
        "server": {
            "address": "vps.slsknet.org",
            "ipEndPoint": "208.76.170.59:2271",
            "state": state,
            "isConnected": connected,
            "isConnecting": false,
            "isLoggedIn": logged_in,
            "isLoggingIn": false,
            "isTransitioning": !logged_in,
        },
    })
}

async fn health_answering(body: Value) -> Result<(), IndexerError> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50))
        .health()
        .await
}

#[tokio::test]
async fn health_passes_while_slskd_is_logged_in_to_soulseek() {
    health_answering(application("Connected, LoggedIn", true, true))
        .await
        .expect("a logged-in slskd is healthy");
}

#[tokio::test]
async fn health_fails_naming_the_state_while_slskd_is_off_the_soulseek_network() {
    for (state, connected) in [("Disconnecting", false), ("Connected", true)] {
        let err = health_answering(application(state, connected, false))
            .await
            .expect_err("an slskd not logged in to Soulseek is unhealthy");

        assert!(
            matches!(err, IndexerError::Other { .. }),
            "not an auth failure, so the re-probe keeps its cadence: {err:?}"
        );
        assert_eq!(
            format!(
                "indexer error: slskd is not logged in to the Soulseek network \
                     (its server state is {state})"
            ),
            err.to_string(),
        );
    }
}

#[tokio::test]
async fn health_never_repeats_an_application_state_it_cannot_read() {
    const MARK: &str = "MARK_SLSKD_ANSWER";
    for body in [
        serde_json::json!({"version": {"full": MARK}}),
        application(MARK, false, false),
    ] {
        let err = health_answering(body)
            .await
            .expect_err("an unreadable application state is unhealthy");

        assert!(
            matches!(err, IndexerError::Parse { .. }) && !err.to_string().contains(MARK),
            "an unreadable state is a parse failure in cider's words: {err:?}"
        );
    }
}

#[tokio::test]
async fn health_maps_forbidden_to_auth_failed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v0/application"))
        .respond_with(ResponseTemplate::new(403).set_body_string("bad key"))
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_millis(50));
    let err = indexer
        .health()
        .await
        .expect_err("403 must surface an error");
    assert!(matches!(err, crate::error::IndexerError::AuthFailed { .. }));
}

#[tokio::test]
async fn delete_fires_when_initiate_fails() {
    // A failed POST still gets a best-effort DELETE (the POST may have created
    // a record before erroring) and search() surfaces the error.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
    let result = indexer.search(search_request()).await;
    assert!(result.is_err(), "an initiate failure surfaces as an error");
    server.verify().await;
}

#[tokio::test]
async fn delete_fires_when_poll_fails() {
    // A poll failure after a successful initiate must still DELETE the record.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let indexer = indexer_for(&server, Duration::from_millis(5), Duration::from_secs(5));
    let result = indexer.search(search_request()).await;
    assert!(result.is_err(), "a poll failure surfaces as an error");
    server.verify().await;
}

#[tokio::test]
async fn a_cancelled_search_still_deletes_the_record() {
    // The fan-out wraps search() in timeout(); when it drops the future
    // mid-poll, the SearchCleanup guard must still DELETE the slskd record.
    // (Against a linear-await cleanup, cancellation skipped the DELETE and
    // leaked the record — slskd's 30-hour-hang failure mode.)
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_string(SEARCH_CREATED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(INCOMPLETE_BODY))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(POLL_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    // A long ceiling keeps the search in the poll loop until we cancel it.
    let indexer = std::sync::Arc::new(indexer_for(
        &server,
        Duration::from_millis(5),
        Duration::from_secs(30),
    ));
    let task = {
        let ix = std::sync::Arc::clone(&indexer);
        tokio::spawn(async move { ix.search(search_request()).await })
    };
    tokio::time::sleep(Duration::from_millis(60)).await;
    task.abort();
    assert!(
        wait_for_delete(&server, Duration::from_secs(3)).await,
        "a cancelled search must still DELETE its slskd record",
    );
}

// The cancelled-path DELETE is detached onto the runtime, so it lands slightly after the abort — this bounds the wait rather than sleeping fixed.
async fn wait_for_delete(server: &MockServer, within: Duration) -> bool {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        let seen = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .any(|req| req.method.as_str() == "DELETE");
        if seen {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn generated_search_ids_are_unique_under_concurrency() {
    // The client owns the search id it polls and deletes; concurrent mints
    // (two searches in the same nanosecond) must never collide.
    let mut handles = Vec::new();
    for _ in 0..64 {
        handles.push(tokio::spawn(async { super::generate_search_id() }));
    }
    let mut ids = std::collections::HashSet::new();
    for handle in handles {
        let id = handle.await.expect("task joins");
        assert!(ids.insert(id), "a duplicate search id was generated");
    }
    assert_eq!(64, ids.len(), "all 64 concurrent ids are distinct");
}

// A `status` response whose body repeats the request — body, line and headers — as an echoing upstream or proxy would.
fn echo(status: u16) -> impl Fn(&Request) -> ResponseTemplate {
    move |request: &Request| {
        ResponseTemplate::new(status).set_body_string(format!(
            "{}\n{} {}\n{:?}",
            String::from_utf8_lossy(&request.body),
            request.method,
            request.url,
            request.headers,
        ))
    }
}

#[tokio::test]
async fn search_error_never_carries_the_echoed_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(echo(401))
        .mount(&server)
        .await;
    let err = indexer_for(&server, Duration::from_millis(1), Duration::from_millis(50))
        .search(search_request())
        .await
        .expect_err("a 401 fails");
    let rendered = format!("{err} {err:?}");
    assert!(
        !rendered.contains("secret"),
        "error must not contain the api key: {rendered}"
    );
    assert!(
        rendered.contains("<redacted>"),
        "the echo is kept, struck: {rendered}"
    );
    assert!(
        matches!(err, IndexerError::AuthFailed { .. }),
        "the upstream error maps to AuthFailed: {err:?}"
    );
}
