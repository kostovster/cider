use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::http::StatusCode;
use cider_api::test_util::AdminApi;
use cider_api::{
    CleanupError, CleanupPort as _, CleanupReport, CleanupRunMode, ManualCleanupRun, RouterDeps,
};
use cider_common::config::SecretString;
use cider_common::settings_validation::EgressPolicy;
use cider_core::WatchQuorumRule;
use cider_events::{BusConfig, EventBus, NoopLibraryPublisher, SafeWebhookUrl, Subscriber};
use cider_http::error::HttpError;
use cider_http::test_util as http_test_util;
use cider_mediaserver::PlexError;
use cider_search::AdapterCache;
use cider_storage::test_util::{TestStorage, storage, store_raw_watch_accounts};
use cider_storage::{CleanupSettingsUpdate, Storage};
use jiff::Timestamp;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::adapters::build_plex;
use crate::config::PlexBlock;
use crate::search_budget::test::freeze_clock;

use super::super::{CleanupEngine, PlanError, RunFailure};
use super::{
    LONG_AGO, MOVIE_KEY, OWNER, event_bus, mount_plex, mounted_accounts, plex_asked, plex_for,
    policy, run_once, watched_by_quorum,
};

#[tokio::test]
async fn a_started_execute_run_is_refused_while_the_policy_is_disabled() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);

    // The seeded row is disabled: execute is refused, report is allowed.
    let refused = engine.start_run(CleanupRunMode::Execute).await;
    assert!(
        matches!(refused, Err(CleanupError::Disabled)),
        "execute on a disabled policy must be rejected",
    );
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("a report starts while disabled, the refused start holding nothing back");
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["report".to_owned()]),
        (ended(&engine).await, recorded_modes(&storage, 1).await),
        "only the report run is recorded, and it leaves the state idle",
    );
    storage.close().await;
}

#[tokio::test]
async fn nothing_starts_on_stored_watch_accounts_that_are_not_a_list_of_accounts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_raw_watch_accounts(&storage, "[1]").await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);

    let run = engine.start_run(CleanupRunMode::Report).await;

    assert!(
        matches!(run, Err(CleanupError::Failed(_))),
        "a run under accounts it cannot read does not start: {run:?}",
    );
    assert_eq!(
        ManualCleanupRun::Idle,
        engine.manual_run(),
        "nothing started"
    );
    storage.close().await;
}

#[tokio::test]
async fn aborted_sweep_records_a_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    // No /accounts mock → the sweep fails and aborts with a reason.
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        Some("cider could not read what it needs from Plex. Its log says why.".to_owned()),
        report.reason,
        "an aborted sweep carries a reason",
    );
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    assert_eq!(1, runs.len(), "even an aborted run is recorded");
    storage.close().await;
}

const PLEX_CALLS: usize = 5;
// Five answers together outlast the router's 30 s request timeout, each within the Plex client's own 10 s.
const PLEX_ANSWERS_AFTER: Duration = Duration::from_secs(8);

// Answers each request once the test releases it, telling the test which path was asked.
struct PacedPlex {
    pages: usize,
    asked: UnboundedSender<String>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Respond for PacedPlex {
    // Blocks the mock server's own thread, never the test's runtime.
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let asked = request.url.path().to_owned();
        let body = if asked == "/accounts" {
            serde_json::json!({ "MediaContainer": { "size": 1, "Account": [
                { "id": OWNER, "name": "owner" }
            ]}})
        } else {
            serde_json::json!({ "MediaContainer": {
                "size": 1, "totalSize": self.pages, "Metadata": [
                    { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": OWNER,
                      "viewedAt": LONG_AGO }
                ]
            }})
        };
        let _ = self.asked.send(asked);
        let _ = self.release.lock().unwrap().recv();
        ResponseTemplate::new(200).set_body_json(body)
    }
}

struct Paced {
    server: MockServer,
    asks: UnboundedReceiver<String>,
    release: mpsc::Sender<()>,
}

async fn paced_plex() -> Paced {
    paced_plex_over(PLEX_CALLS - 1).await
}

async fn paced_plex_over(pages: usize) -> Paced {
    let (asked, asks) = unbounded_channel();
    let (release, released) = mpsc::channel();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(PacedPlex {
            pages,
            asked,
            release: Mutex::new(released),
        })
        .mount(&server)
        .await;
    Paced {
        server,
        asks,
        release,
    }
}

// The recorded runs' modes, newest first, once there are `count` of them.
async fn recorded_modes(storage: &Storage, count: usize) -> Vec<String> {
    let recorded = async {
        loop {
            let runs = storage.cleanup_runs().recent(10).await.expect("runs");
            if count <= runs.len() {
                return runs.into_iter().map(|run| run.mode).collect();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), recorded)
        .await
        .unwrap_or_default()
}

#[tokio::test]
async fn a_report_slower_than_the_request_timeout_is_still_recorded() {
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let api = AdminApi::over(|storage| RouterDeps {
        cleanup: Arc::new(engine_for(&storage, &server)),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    let frozen = freeze_clock();

    let answers = async {
        for _ in 0..PLEX_CALLS {
            asks.recv().await.expect("the run asks Plex");
            tokio::time::advance(PLEX_ANSWERS_AFTER).await;
            release.send(()).expect("Plex waits for the release");
        }
    };
    let ((status, _body), _answered) = tokio::join!(
        api.request("POST", "/api/cleanup/run", None),
        tokio::time::timeout(Duration::from_mins(2), answers),
    );
    drop(frozen);
    tokio::time::resume();

    assert_eq!(
        (StatusCode::ACCEPTED, vec!["report".to_owned()]),
        (status, recorded_modes(&api.storage, 1).await),
        "the start is answered at once, and the run is recorded however long Plex takes",
    );
    api.storage.close().await;
}

// The pages of 11,508 views at 200 a page, a real library's history.
const LONG_HISTORY_PAGES: usize = 58;

#[tokio::test]
async fn cider_s_own_limit_never_holds_a_long_watch_history_for_a_minute() {
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex_over(LONG_HISTORY_PAGES).await;
    let TestStorage { storage, dir: _dir } = storage().await;
    let plex = build_plex(
        &PlexBlock {
            url: Some(server.uri()),
            token: Some(SecretString::new("token")),
            ..PlexBlock::default()
        },
        EgressPolicy::new(true),
    )
    .expect("the Plex settings build a client")
    .map(Arc::new);
    let engine = CleanupEngine::new(
        storage.clone(),
        AdapterCache::default(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        plex,
    );
    let frozen = freeze_clock();
    let started = tokio::time::Instant::now();

    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    let answers = async {
        for _ in 0..=LONG_HISTORY_PAGES {
            asks.recv().await.expect("the run asks Plex");
            tokio::time::advance(Duration::from_millis(50)).await;
            release.send(()).expect("Plex waits for the release");
        }
    };
    let _answered = tokio::time::timeout(Duration::from_mins(2), answers).await;
    let took = started.elapsed();
    drop(frozen);
    tokio::time::resume();

    assert!(
        took < Duration::from_secs(5),
        "Plex answered 59 calls in 50 ms each, and the run took {took:?}",
    );
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["report".to_owned()]),
        (ended(&engine).await, recorded_modes(&storage, 1).await),
        "the report is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_second_start_is_refused_while_a_started_run_lasts_and_not_after() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    let started = engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the first run starts");
    asks.recv().await.expect("the run asks Plex");

    let refused = engine.start_run(CleanupRunMode::Report).await;
    let running = engine.manual_run();
    drop(release);
    let first = ended(&engine).await;
    let again = engine.start_run(CleanupRunMode::Report).await;

    assert!(
        matches!(refused, Err(CleanupError::AlreadyRunning)),
        "one run at a time: {refused:?}",
    );
    assert_eq!(
        (started, ManualCleanupRun::Idle),
        (running, first),
        "the refused start leaves the running run as it was",
    );
    assert!(again.is_ok(), "an ended run refuses no start: {again:?}");
    ended(&engine).await;
    storage.close().await;
}

#[tokio::test]
async fn a_start_is_refused_while_the_scheduled_run_lasts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    let scheduled = fired(&engine);
    asks.recv().await.expect("the scheduled run asks Plex");

    let refused = engine.start_run(CleanupRunMode::Report).await;
    let state = engine.manual_run();
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    assert!(
        matches!(refused, Err(CleanupError::AlreadyRunning)),
        "the scheduled run counts as a run: {refused:?}",
    );
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["execute".to_owned()]),
        (state, recorded_modes(&storage, 1).await),
        "the state is of runs started by hand, and only the scheduled run is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_scheduled_run_waits_for_a_started_report_and_then_runs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    let mut asked = vec![asks.recv().await.expect("the report asks Plex")];

    let scheduled = fired(&engine);
    tokio::task::yield_now().await;
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    while let Ok(path) = asks.try_recv() {
        asked.push(path);
    }
    let one_run = std::iter::once("/accounts")
        .chain(std::iter::repeat_n(
            "/status/sessions/history/all",
            PLEX_CALLS - 1,
        ))
        .collect::<Vec<_>>();
    assert_eq!(
        (
            one_run.repeat(2),
            vec!["execute".to_owned(), "report".to_owned()]
        ),
        (
            asked.iter().map(String::as_str).collect(),
            recorded_modes(&storage, 2).await,
        ),
        "the scheduled run asks Plex nothing until the report has ended, and is not skipped",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_scheduled_run_that_waited_cleans_nothing_once_the_policy_is_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    asks.recv().await.expect("the report asks Plex");

    let scheduled = fired(&engine);
    tokio::task::yield_now().await;
    store_policy(&storage, false).await;
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    assert_eq!(
        vec!["report".to_owned()],
        recorded_modes(&storage, 1).await,
        "the policy is the one stored when the run's turn comes",
    );
    storage.close().await;
}

// An engine whose one attempt at each Plex request leaves no backoff to wait out.
fn engine_asking_once(storage: &Storage, server: &MockServer) -> CleanupEngine {
    CleanupEngine::new(
        storage.clone(),
        AdapterCache::default(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        Some(Arc::new(plex_asked(server, 1))),
    )
}

// Lets the Plex client's own 10 s run out once Plex is asked.
async fn time_out_plex(asks: &mut UnboundedReceiver<String>) {
    asks.recv().await.expect("the run asks Plex");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
}

// The recorded runs' modes and reasons, newest first.
async fn recorded_reasons(storage: &Storage) -> Vec<(String, Option<String>)> {
    storage
        .cleanup_runs()
        .recent(10)
        .await
        .expect("runs")
        .into_iter()
        .map(|run| {
            let report: CleanupReport =
                serde_json::from_str(&run.report).expect("a recorded report reads back");
            (run.mode, report.reason)
        })
        .collect()
}

#[tokio::test]
async fn a_started_run_plex_times_out_records_the_plain_reason_and_reads_idle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Paced {
        server,
        mut asks,
        release: _held,
    } = paced_plex().await;
    let engine = engine_asking_once(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the run starts");

    time_out_plex(&mut asks).await;
    ended(&engine).await;

    assert_eq!(
        (
            ManualCleanupRun::Idle,
            vec![(
                "report".to_owned(),
                Some("Plex took too long to answer.".to_owned()),
            )],
        ),
        (engine.manual_run(), recorded_reasons(&storage).await),
        "a stopped run is over and among the recorded ones, in cider's own words",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_scheduled_run_plex_times_out_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release: _held,
    } = paced_plex().await;
    let scheduled = fired(&engine_asking_once(&storage, &server));

    time_out_plex(&mut asks).await;
    scheduled.await.expect("the scheduled run ends");

    assert_eq!(
        vec![(
            "execute".to_owned(),
            Some("Plex took too long to answer.".to_owned()),
        )],
        recorded_reasons(&storage).await,
        "a scheduled run tells it in the words a started one does",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stopped_run_tells_webhooks_the_plain_reason_and_nothing_plex_said() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let plex = MockServer::start().await;
    Mock::given(path("/accounts"))
        .respond_with(ResponseTemplate::new(401).set_body_string("no such token"))
        .mount(&plex)
        .await;
    let webhook = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&webhook)
        .await;
    let (bus, dispatcher) = EventBus::start(
        BusConfig::default(),
        vec![Subscriber::new(
            "hook",
            SafeWebhookUrl::from_url_trusted(webhook.uri().parse().expect("uri")),
            None,
            vec!["*".to_owned()],
        )],
    )
    .expect("event bus");

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&plex),
        &policy(true),
    )
    .await;
    drop(bus);
    dispatcher.await.expect("the bus delivers what it holds");

    let told: Vec<serde_json::Value> = webhook
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| request.body_json::<serde_json::Value>().expect("json"))
        .map(|event| event["data"]["reason"].clone())
        .collect();
    assert_eq!(
        vec![serde_json::json!(
            "Plex did not accept cider's token. Check it under Settings → Media servers."
        )],
        told,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_whose_report_cannot_be_saved_reads_unsaved_until_the_next_start() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);
    cider_test_support::fail_inserts(&storage, "cleanup_runs").await;
    let before = Timestamp::now().as_second();

    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the run starts");
    let ManualCleanupRun::Unsaved {
        mode,
        ended_at,
        message,
    } = ended(&engine).await
    else {
        panic!("a run with no recorded report reads unsaved");
    };
    let listed = recorded_reasons(&storage).await;
    cider_test_support::clear_insert_fault(&storage, "cleanup_runs").await;
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("an unsaved run refuses no start");

    assert_eq!(
        (
            CleanupRunMode::Report,
            "cider could not save the report. Its log says why.",
            Vec::new(),
            ManualCleanupRun::Idle,
        ),
        (mode, message.as_str(), listed, ended(&engine).await),
        "the lost run is not in the list, and the next run replaces it",
    );
    assert!(
        (before..=Timestamp::now().as_second()).contains(&ended_at),
        "it is dated when it ended",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_the_library_cannot_be_read_for_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    cider_test_support::drop_table(&storage, "movies").await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: Vec::new(),
            accounts: mounted_accounts(),
            skipped: 0,
            reason: Some(
                "cider could not match the watch history to the library. Its log says why."
                    .to_owned()
            ),
        },
        report,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_over_a_plex_with_no_accounts_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(path("/accounts"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "MediaContainer": { "size": 0, "Account": [] } }),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(path("/status/sessions/history/all"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "MediaContainer": { "size": 0, "totalSize": 0 } }),
            ),
        )
        .mount(&server)
        .await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        Some("Plex lists no accounts, so there are no watches to count.".to_owned()),
        report.reason,
    );
    storage.close().await;
}

#[test]
fn a_plex_failure_reads_as_cider_s_own_sentence_and_never_as_what_plex_said() {
    const SAID: &str = "http://plex.example/?X-Plex-Token=secret";
    let unreachable = |source| PlexError::Unreachable { source };
    let cases = [
        (
            PlexError::AuthFailed {
                reason: SAID.to_owned(),
            },
            RunFailure::PlexToken,
        ),
        (unreachable(HttpError::Timeout), RunFailure::PlexTimeout),
        (
            unreachable(HttpError::Connect(SAID.to_owned())),
            RunFailure::PlexUnreachable,
        ),
        (
            unreachable(HttpError::Decode(SAID.to_owned())),
            RunFailure::PlexUnread,
        ),
        (PlexError::Redirected, RunFailure::PlexUnread),
        (
            PlexError::NotFound {
                path: SAID.to_owned(),
            },
            RunFailure::PlexUnread,
        ),
        (
            PlexError::EgressRefused {
                source: http_test_util::egress_refused(SAID),
            },
            RunFailure::PlexUnread,
        ),
        (
            PlexError::Rejected {
                reason: SAID.to_owned(),
            },
            RunFailure::PlexUnread,
        ),
    ];
    for (err, expected) in cases {
        let sweep = RunFailure::from(&err);
        let plan = RunFailure::from(&PlanError::Plex(err));
        assert_eq!((expected, expected), (sweep, plan));
        assert!(
            !expected.to_string().contains("http"),
            "{expected:?} repeats no address",
        );
    }
    assert_eq!(
        RunFailure::Planning,
        RunFailure::from(&PlanError::File(SAID.to_owned())),
        "a failure of cider's own side is not Plex's",
    );
}

fn engine_for(storage: &Storage, server: &MockServer) -> CleanupEngine {
    CleanupEngine::new(
        storage.clone(),
        AdapterCache::default(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        Some(Arc::new(plex_for(server))),
    )
}

fn fired(engine: &CleanupEngine) -> tokio::task::JoinHandle<()> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.fire().await })
}

async fn ended(engine: &CleanupEngine) -> ManualCleanupRun {
    let ended = async {
        while matches!(engine.manual_run(), ManualCleanupRun::Running { .. }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("the run ends");
    engine.manual_run()
}

async fn store_policy(storage: &Storage, enabled: bool) {
    storage
        .cleanup_settings()
        .put(
            &CleanupSettingsUpdate {
                enabled,
                report_only: false,
                cadence: "daily".to_owned(),
                schedule_time: "05:00".to_owned(),
                weekday: None,
                margin_hours: 48,
                watch_accounts: Vec::new(),
                watch_quorum_rule: WatchQuorumRule::AtLeastHalf,
            },
            1,
        )
        .await
        .expect("the policy is stored");
}
