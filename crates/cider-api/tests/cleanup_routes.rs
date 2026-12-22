#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::test_util::AdminApi;
use cider_api::{
    CleanupAccount, CleanupError, CleanupPort, CleanupRunMode, ManualCleanupRun, NullCleanup,
    RouterDeps,
};
use cider_storage::NewCleanupRun;
use cider_storage::test_util::store_raw_watch_accounts;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const STARTED_AT: i64 = 1_700_000_000;

// Starts one run and never ends it.
struct RecordingCleanup {
    run: Mutex<ManualCleanupRun>,
}

impl RecordingCleanup {
    fn new() -> Arc<Self> {
        Self::at(ManualCleanupRun::Idle)
    }

    fn at(run: ManualCleanupRun) -> Arc<Self> {
        Arc::new(Self {
            run: Mutex::new(run),
        })
    }
}

#[async_trait]
impl CleanupPort for RecordingCleanup {
    async fn plex_accounts(&self) -> Result<Vec<CleanupAccount>, CleanupError> {
        Ok(vec![
            CleanupAccount {
                id: 1,
                name: "kostovster".to_owned(),
            },
            CleanupAccount {
                id: 2,
                name: "guest".to_owned(),
            },
        ])
    }

    async fn start_run(&self, mode: CleanupRunMode) -> Result<ManualCleanupRun, CleanupError> {
        let mut run = self.run.lock().unwrap();
        if matches!(*run, ManualCleanupRun::Running { .. }) {
            return Err(CleanupError::AlreadyRunning);
        }
        *run = ManualCleanupRun::Running {
            mode,
            since: STARTED_AT,
        };
        Ok(run.clone())
    }

    fn manual_run(&self) -> ManualCleanupRun {
        self.run.lock().unwrap().clone()
    }
}

async fn serve(cleanup: Arc<dyn CleanupPort>) -> AdminApi {
    AdminApi::over(|storage| RouterDeps {
        cleanup,
        ..RouterDeps::for_tests(storage)
    })
    .await
}

fn plex_not_connected() -> Value {
    json!({
        "code": "conflict",
        "message": "Watched-media cleanup needs a Plex server. \
                    Connect one under Settings → Media servers.",
    })
}

fn valid_put_body() -> Value {
    json!({
        "enabled": true,
        "report_only": true,
        "cadence": "weekly",
        "schedule_time": "04:30",
        "weekday": 6,
        "margin_hours": 72,
        "watch_accounts": [
            { "id": 1, "name": "kostovster" },
            { "id": 2, "name": "guest" }
        ],
        "watch_quorum_rule": "half"
    })
}

fn five_accounts() -> Value {
    json!([
        { "id": 1, "name": "owner" },
        { "id": 2, "name": "kim" },
        { "id": 3, "name": "Robin" },
        { "id": 4, "name": "alex" },
        { "id": 5, "name": "jo" }
    ])
}

#[tokio::test]
async fn get_returns_the_seeded_safe_defaults() {
    let h = serve(RecordingCleanup::new()).await;
    let (status, body) = h.request("GET", "/api/cleanup", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!(false), body["enabled"], "fresh install is disabled");
    assert_eq!(json!(true), body["report_only"], "and report-only");
    assert_eq!(json!("daily"), body["cadence"]);
    assert_eq!(json!("05:00"), body["schedule_time"]);
    assert_eq!(json!(48), body["margin_hours"]);
    assert_eq!(json!([]), body["watch_accounts"]);
    h.storage.close().await;
}

#[tokio::test]
async fn put_round_trips_and_get_reflects_the_stored_policy() {
    let h = serve(RecordingCleanup::new()).await;
    let (status, stored) = h
        .request("PUT", "/api/cleanup", Some(valid_put_body()))
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!("weekly"), stored["cadence"]);
    assert_eq!(json!(6), stored["weekday"]);
    let (status, reread) = h.request("GET", "/api/cleanup", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(stored, reread, "GET returns exactly what PUT stored");
    assert_eq!(json!("kostovster"), reread["watch_accounts"][0]["name"]);
    h.storage.close().await;
}

#[tokio::test]
async fn put_rejects_invalid_policies_with_400() {
    let h = serve(RecordingCleanup::new()).await;
    let mut bad_cadence = valid_put_body();
    bad_cadence["cadence"] = json!("hourly");
    let mut bad_time = valid_put_body();
    bad_time["schedule_time"] = json!("5am");
    let mut weekly_no_day = valid_put_body();
    weekly_no_day["weekday"] = Value::Null;
    // The quorum is derived from watch_accounts now; the retired field is
    // no longer part of the contract, so sending it is a deny_unknown_fields 400.
    let mut retired_quorum = valid_put_body();
    retired_quorum["required_watchers"] = json!(2);
    let mut unknown_field = valid_put_body();
    unknown_field["surprise"] = json!(true);
    for (label, body) in [
        ("bad cadence", bad_cadence),
        ("bad time", bad_time),
        ("weekly without weekday", weekly_no_day),
        ("retired required_watchers field", retired_quorum),
        ("unknown body field", unknown_field),
    ] {
        let (status, _body) = h.request("PUT", "/api/cleanup", Some(body)).await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "{label} must be rejected at the write boundary",
        );
    }
    let (_, reread) = h.request("GET", "/api/cleanup", None).await;
    assert_eq!(
        json!(false),
        reread["enabled"],
        "no rejected PUT reached storage",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_rejects_a_zero_margin_and_leaves_the_stored_one_alone() {
    let h = serve(RecordingCleanup::new()).await;
    let mut zero_margin = valid_put_body();
    zero_margin["margin_hours"] = json!(0);
    let (status, _body) = h.request("PUT", "/api/cleanup", Some(zero_margin)).await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a zero margin deletes the moment the watch quorum flips",
    );
    let (_, reread) = h.request("GET", "/api/cleanup", None).await;
    assert_eq!(
        json!(48),
        reread["margin_hours"],
        "the rejected PUT never reached storage",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn runs_listing_serves_persisted_reports_newest_first() {
    let h = serve(RecordingCleanup::new()).await;
    let (status, body) = h.request("GET", "/api/cleanup/runs", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!([]), body, "empty before any run");
    for (ran_at, mode) in [(1_000_i64, "report"), (2_000, "execute")] {
        h.storage
            .cleanup_runs()
            .record(&NewCleanupRun {
                ran_at,
                mode: mode.to_owned(),
                report: json!({
                    "movies": [], "episodes": [], "accounts": [],
                    "skipped": 0, "reason": null
                })
                .to_string(),
            })
            .await
            .expect("record run");
    }
    let (status, body) = h.request("GET", "/api/cleanup/runs", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(2, body.as_array().expect("array").len());
    assert_eq!(json!("execute"), body[0]["mode"], "newest first");
    assert_eq!(json!(2000), body[0]["ran_at"]);
    h.storage.close().await;
}

#[tokio::test]
async fn a_start_answers_202_with_the_running_run_of_the_mode_asked_for() {
    for (uri, mode) in [
        ("/api/cleanup/run", "report"),
        ("/api/cleanup/run?mode=report", "report"),
        ("/api/cleanup/run?mode=execute", "execute"),
    ] {
        let h = serve(RecordingCleanup::new()).await;
        let running = json!({ "state": "running", "mode": mode, "since": STARTED_AT });

        let started = h.request("POST", uri, None).await;
        let read = h.request("GET", "/api/cleanup/run", None).await;

        assert_eq!(
            (
                (StatusCode::ACCEPTED, running.clone()),
                (StatusCode::OK, running)
            ),
            (started, read),
            "{uri} starts a run and the read follows it",
        );
        h.storage.close().await;
    }
}

#[tokio::test]
async fn a_start_in_an_unknown_mode_is_a_400_and_starts_nothing() {
    let h = serve(RecordingCleanup::new()).await;

    let (status, body) = h.request("POST", "/api/cleanup/run?mode=bogus", None).await;
    let (_, read) = h.request("GET", "/api/cleanup/run", None).await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!("mode must be one of report, execute; got `bogus`"),
            json!({ "state": "idle" }),
        ),
        (status, body["message"].clone(), read),
        "the refusal names the modes",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_start_while_a_run_lasts_is_a_409_saying_so() {
    let h = serve(RecordingCleanup::at(ManualCleanupRun::Running {
        mode: CleanupRunMode::Report,
        since: STARTED_AT,
    }))
    .await;

    let refused = h.request("POST", "/api/cleanup/run", None).await;

    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!({
                "code": "conflict",
                "message": "A cleanup is already running. Try again once it has ended.",
            }),
        ),
        refused,
        "a second start is refused",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_unsaved_run_is_served_with_its_message() {
    let h = serve(RecordingCleanup::at(ManualCleanupRun::Unsaved {
        mode: CleanupRunMode::Execute,
        ended_at: STARTED_AT,
        message: "cider could not save the report. Its log says why.".to_owned(),
    }))
    .await;

    let read = h.request("GET", "/api/cleanup/run", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "state": "unsaved",
                "mode": "execute",
                "ended_at": STARTED_AT,
                "message": "cider could not save the report. Its log says why.",
            }),
        ),
        read,
        "the read says which run was not saved, when it ended and why",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn accounts_lists_the_port_accounts() {
    let h = serve(RecordingCleanup::new()).await;
    let (status, body) = h.request("GET", "/api/cleanup/accounts", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        json!([
            { "id": 1, "name": "kostovster" },
            { "id": 2, "name": "guest" }
        ]),
        body,
    );
    h.storage.close().await;
}

// Plex not connected is the operator's to fix, and the steady state of a
// Jellyfin-only install: a 409 naming the fix, never a 503
// that logs as a server failure and reads as "try again later".
#[tokio::test]
async fn null_cleanup_answers_409_naming_the_fix_for_run_and_accounts() {
    let h = serve(Arc::new(NullCleanup)).await;
    let (status, body) = h.request("GET", "/api/cleanup/accounts", None).await;
    assert_eq!(StatusCode::CONFLICT, status);
    assert_eq!(plex_not_connected(), body);
    let (status, body) = h.request("POST", "/api/cleanup/run", None).await;
    assert_eq!(StatusCode::CONFLICT, status);
    assert_eq!(plex_not_connected(), body);
    let (status, body) = h
        .request("POST", "/api/cleanup/run?mode=execute", None)
        .await;
    assert_eq!(StatusCode::CONFLICT, status);
    assert_eq!(plex_not_connected(), body);
    // The storage-backed policy surface stays fully usable without Plex.
    let (status, _body) = h.request("GET", "/api/cleanup", None).await;
    assert_eq!(StatusCode::OK, status);
    h.storage.close().await;
}

#[tokio::test]
async fn cleanup_routes_require_authentication() {
    let h = serve(RecordingCleanup::new()).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/cleanup")
        .body(Body::empty())
        .expect("request");
    let resp = h.router.clone().oneshot(request).await.expect("response");
    assert_eq!(StatusCode::UNAUTHORIZED, resp.status());
    h.storage.close().await;
}

#[tokio::test]
async fn the_policy_serves_the_watch_quorum_its_accounts_derive() {
    let h = serve(RecordingCleanup::new()).await;
    let (_, fresh) = h.request("GET", "/api/cleanup", None).await;
    let mut five = valid_put_body();
    five["watch_accounts"] = five_accounts();
    let (status, stored) = h.request("PUT", "/api/cleanup", Some(five)).await;
    let (_, reread) = h.request("GET", "/api/cleanup", None).await;

    assert_eq!(
        (json!(1), StatusCode::OK, json!(3), json!(3)),
        (
            fresh["watch_quorum"].clone(),
            status,
            stored["watch_quorum"].clone(),
            reread["watch_quorum"].clone(),
        ),
        "no ticked account needs one watch, and five need three, on the write and the read",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_upgraded_policy_serves_at_least_half_and_its_quorum() {
    let h = serve(RecordingCleanup::new()).await;
    store_raw_watch_accounts(&h.storage, &five_accounts().to_string()).await;

    let (status, body) = h.request("GET", "/api/cleanup", None).await;

    assert_eq!(
        (StatusCode::OK, json!("half"), json!(3)),
        (
            status,
            body["watch_quorum_rule"].clone(),
            body["watch_quorum"].clone()
        ),
        "five accounts stored before the rule existed keep at least half: three of them",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_any_two_serves_a_quorum_of_two_for_five_accounts() {
    let h = serve(RecordingCleanup::new()).await;
    let mut any_two = valid_put_body();
    any_two["watch_accounts"] = five_accounts();
    any_two["watch_quorum_rule"] = json!("any_two");

    let (status, stored) = h.request("PUT", "/api/cleanup", Some(any_two)).await;
    let (_, reread) = h.request("GET", "/api/cleanup", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!("any_two"),
            json!(2),
            json!("any_two"),
            json!(2)
        ),
        (
            status,
            stored["watch_quorum_rule"].clone(),
            stored["watch_quorum"].clone(),
            reread["watch_quorum_rule"].clone(),
            reread["watch_quorum"].clone(),
        ),
        "any two of five accounts is two, on the write and the read",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_without_or_with_an_unknown_quorum_rule_is_400_and_stores_nothing() {
    let h = serve(RecordingCleanup::new()).await;
    let (_, before) = h.request("GET", "/api/cleanup", None).await;
    let mut without = valid_put_body();
    without
        .as_object_mut()
        .expect("the body is an object")
        .remove("watch_quorum_rule");
    let mut unknown = valid_put_body();
    unknown["watch_quorum_rule"] = json!("three");

    let mut answers = Vec::new();
    for body in [without, unknown] {
        let (status, answer) = h.request("PUT", "/api/cleanup", Some(body)).await;
        answers.push((status, answer["code"].clone()));
    }
    let (_, after) = h.request("GET", "/api/cleanup", None).await;

    assert_eq!(
        (
            vec![
                (StatusCode::BAD_REQUEST, json!("bad_request")),
                (StatusCode::BAD_REQUEST, json!("bad_request")),
            ],
            before,
        ),
        (answers, after),
        "a policy without its quorum rule, or with one cider does not know, is refused and \
         nothing is stored",
    );
    h.storage.close().await;
}
