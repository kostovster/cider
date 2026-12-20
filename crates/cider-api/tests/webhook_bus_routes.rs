// The bus cannot be driven end-to-end here: `SafeWebhookUrl` rejects loopback under every opt-in, so no REST-created subscriber can point at a local wiremock.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::http::StatusCode;
use cider_api::RouterDeps;
use cider_api::test_util::AdminApi;
use cider_common::settings_validation::EgressPolicy;
use cider_storage::{NewSubscriber, Storage};
use jiff::Timestamp;
use serde_json::{Value, json};

// A public https target the SSRF guard accepts under either opt-in.
const PUBLIC_URL: &str = "https://hooks.example.com/cider";
const OTHER_URL: &str = "https://hooks.example.com/other";
// An RFC-1918 target the guard accepts only while `allow_private` is on.
const PRIVATE_URL: &str = "http://192.168.1.50/hook";
const USERINFO_REFUSAL: &str = "webhook url must not contain a username or password; \
     send a token in the bearer field instead";

// One live policy cell reaches every leg, exactly as the composition root wires it, so a test can flip the opt-in mid-run through the real PUT.
async fn serve(allow_private: bool) -> AdminApi {
    let egress = EgressPolicy::new(allow_private);
    AdminApi::over(|storage| RouterDeps {
        // Production wires one cache carrying the same live policy cell the
        // write boundary uses (apps/ciderd/src/main.rs), so the harness must too
        // — otherwise the runtime-dial guard reads a policy the operator never
        // set.
        adapter_cache: cider_search::AdapterCache::with_policy(egress.clone()),
        egress,
        ..RouterDeps::for_tests(storage)
    })
    .await
}

fn subscriber_body(name: &str, url: &str) -> Value {
    json!({
        "name": name,
        "url": url,
        "event_filter": "cider.media.*",
        "enabled": true,
    })
}

async fn create_subscriber(api: &AdminApi, name: &str, url: &str) -> i64 {
    let (status, body) = api
        .request("POST", "/api/webhooks", Some(subscriber_body(name, url)))
        .await;
    assert_eq!(StatusCode::CREATED, status, "create failed: {body}");
    body["id"]
        .as_i64()
        .expect("created subscriber carries an id")
}

// `recent` reads the live per-subscriber health handle, so `200` means registered and `404` means it is not on the list.
async fn is_live(api: &AdminApi, id: i64) -> bool {
    let (status, _) = api
        .request("GET", &format!("/api/webhooks/{id}/recent"), None)
        .await;
    match status {
        StatusCode::OK => true,
        StatusCode::NOT_FOUND => false,
        other => panic!("unexpected recent-health status: {other}"),
    }
}

async fn set_allow_private(api: &AdminApi, allow_private: bool) {
    let (status, current) = api.request("GET", "/api/webhooks-settings", None).await;
    assert_eq!(StatusCode::OK, status, "settings read failed: {current}");
    let (status, body) = api
        .request(
            "PUT",
            "/api/webhooks-settings",
            Some(json!({
                "workers": current["workers"],
                "allow_private": allow_private,
                "import_poll_secs": current["import_poll_secs"],
                "rss_sync_secs": current["rss_sync_secs"],
                "rss_min_recheck_secs": current["rss_min_recheck_secs"],
                "episode_sync_horizon_secs": current["episode_sync_horizon_secs"],
            })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "settings write failed: {body}");
}

#[tokio::test]
async fn a_created_webhook_reaches_the_live_bus_without_a_restart() {
    let harness = serve(false).await;
    let id = create_subscriber(&harness, "ops", PUBLIC_URL).await;
    assert!(
        is_live(&harness, id).await,
        "a subscriber created after boot must be delivering, not waiting for a restart",
    );
}

#[tokio::test]
async fn renaming_a_webhook_moves_its_live_registration() {
    let harness = serve(false).await;
    let id = create_subscriber(&harness, "ops", PUBLIC_URL).await;

    let (status, body) = harness
        .request(
            "PATCH",
            &format!("/api/webhooks/{id}"),
            Some(json!({ "name": "ops-renamed", "url": OTHER_URL })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "patch failed: {body}");
    assert_eq!(OTHER_URL, body["url"], "the row took the new URL");

    // The bus keys health by name, so this only holds if the edit rebuilt the
    // list; a list frozen at the pre-edit name would answer 404.
    assert!(
        is_live(&harness, id).await,
        "an edited subscriber must stay on the live list under its new identity",
    );
}

#[tokio::test]
async fn disabling_a_webhook_drops_it_from_the_live_bus() {
    let harness = serve(false).await;
    let kept = create_subscriber(&harness, "kept", PUBLIC_URL).await;
    let id = create_subscriber(&harness, "ops", OTHER_URL).await;
    assert!(
        is_live(&harness, id).await,
        "an enabled subscriber starts on the live list",
    );

    let (status, body) = harness
        .request(
            "PATCH",
            &format!("/api/webhooks/{id}"),
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "patch failed: {body}");
    assert!(
        !is_live(&harness, id).await,
        "a disabled subscriber must stop receiving immediately",
    );
    assert!(
        is_live(&harness, kept).await,
        "disabling one subscriber must not disturb the others",
    );
}

#[tokio::test]
async fn deleting_a_webhook_drops_it_from_the_live_bus() {
    let harness = serve(false).await;
    let kept = create_subscriber(&harness, "kept", PUBLIC_URL).await;
    let removed = create_subscriber(&harness, "removed", OTHER_URL).await;

    let (status, _) = harness
        .request("DELETE", &format!("/api/webhooks/{removed}"), None)
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    assert!(
        is_live(&harness, kept).await,
        "deleting one subscriber must not disturb the others",
    );
    let (status, _) = harness
        .request("GET", &format!("/api/webhooks/{removed}/recent"), None)
        .await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "a deleted subscriber must stop receiving immediately",
    );
}

#[tokio::test]
async fn flipping_the_private_opt_in_refilters_the_live_bus() {
    let harness = serve(true).await;
    let public = create_subscriber(&harness, "ops", PUBLIC_URL).await;
    let lan = create_subscriber(&harness, "lan", PRIVATE_URL).await;
    assert!(
        is_live(&harness, lan).await,
        "the LAN row starts deliverable"
    );

    set_allow_private(&harness, false).await;
    assert!(
        !is_live(&harness, lan).await,
        "withdrawing the opt-in must stop delivery to a private target, not wait for a restart",
    );
    assert!(
        is_live(&harness, public).await,
        "the public target is unaffected by the opt-in",
    );

    set_allow_private(&harness, true).await;
    assert!(
        is_live(&harness, lan).await,
        "restoring the opt-in must re-admit the private target",
    );
}

#[tokio::test]
async fn a_rejected_write_leaves_the_live_bus_unchanged() {
    let harness = serve(false).await;
    let id = create_subscriber(&harness, "ops", PUBLIC_URL).await;

    // A private target under default-deny is a 400 at the write boundary, so the
    // row never changes — and the refresh sits after the write, so neither does
    // the live list.
    let (status, _) = harness
        .request(
            "PATCH",
            &format!("/api/webhooks/{id}"),
            Some(json!({ "url": PRIVATE_URL })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);

    // A delete of a row that does not exist is a 404 before any write happens.
    let (status, _) = harness.request("DELETE", "/api/webhooks/9999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);

    assert!(
        is_live(&harness, id).await,
        "a rejected write must leave the live subscriber list exactly as it was",
    );
    let (status, body) = harness
        .request("GET", &format!("/api/webhooks/{id}"), None)
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(PUBLIC_URL, body["url"], "the stored row is unchanged too");
}

#[tokio::test]
async fn a_duplicate_subscriber_name_is_rejected() {
    let harness = serve(false).await;
    let id = create_subscriber(&harness, "ops", PUBLIC_URL).await;

    let (status, _) = harness
        .request(
            "POST",
            "/api/webhooks",
            Some(subscriber_body("ops", OTHER_URL)),
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "the bus keys health by name, so a second row may not take a name already in use",
    );
    assert!(
        is_live(&harness, id).await,
        "the rejected create must leave the existing subscriber alone",
    );
}

#[tokio::test]
async fn renaming_onto_an_existing_name_is_rejected() {
    let harness = serve(false).await;
    let ops = create_subscriber(&harness, "ops", PUBLIC_URL).await;
    let other = create_subscriber(&harness, "other", OTHER_URL).await;

    let (status, _) = harness
        .request(
            "PATCH",
            &format!("/api/webhooks/{other}"),
            Some(json!({ "name": "ops" })),
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "a rename onto another row's name must be refused",
    );

    // Re-submitting a row's own name is not a collision with itself.
    let (status, body) = harness
        .request(
            "PATCH",
            &format!("/api/webhooks/{ops}"),
            Some(json!({ "name": "ops", "event_filter": "cider.indexer.*" })),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "self-rename must pass: {body}");
    assert!(is_live(&harness, ops).await && is_live(&harness, other).await);
}

#[tokio::test]
async fn a_webhook_url_with_a_username_or_password_is_refused_on_create_and_edit() {
    let harness = serve(false).await;
    let id = create_subscriber(&harness, "ops", PUBLIC_URL).await;
    for raw in [
        "https://user:pass@hooks.example.com/cider",
        "https://user@hooks.example.com/cider",
        "https://:pass@hooks.example.com/cider",
    ] {
        let (status, body) = harness
            .request("POST", "/api/webhooks", Some(subscriber_body("new", raw)))
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "create must refuse {raw}: {body}"
        );
        assert!(
            body.to_string().contains(USERINFO_REFUSAL),
            "the create refusal of {raw} names the fix: {body}"
        );

        let (status, body) = harness
            .request(
                "PATCH",
                &format!("/api/webhooks/{id}"),
                Some(json!({ "url": raw })),
            )
            .await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "edit must refuse {raw}: {body}"
        );
        assert!(
            body.to_string().contains(USERINFO_REFUSAL),
            "the edit refusal of {raw} names the fix: {body}"
        );
    }
    let (status, body) = harness
        .request("GET", &format!("/api/webhooks/{id}"), None)
        .await;
    assert_eq!(
        StatusCode::OK,
        status,
        "the subscriber still reads back: {body}"
    );
    assert_eq!(PUBLIC_URL, body["url"], "the stored row is unchanged");
}

#[tokio::test]
async fn a_stored_webhook_url_with_userinfo_still_delivers() {
    // Only writes refuse userinfo: a row already stored with it keeps
    // receiving deliveries.
    const HOOK_PATH: &str = "/hook";
    let (hook, hook_url) = cider_test_support::mocks::webhook_mock_on_private_ip(HOOK_PATH).await;
    let with_userinfo = hook_url.replacen("http://", "http://user:pass@", 1);
    let harness = serve(true).await;
    let stored = harness
        .storage
        .subscribers()
        .create(&NewSubscriber {
            name: "ops".to_owned(),
            url: with_userinfo,
            event_filter: "cider.media.*".to_owned(),
            bearer: None,
            enabled: true,
            created_at: Timestamp::now(),
        })
        .await
        .expect("the subscriber row is stored");

    let (status, body) = harness
        .request("POST", &format!("/api/webhooks/{}/test", stored.id), None)
        .await;

    assert_eq!(
        StatusCode::OK,
        status,
        "the test delivery reports a verdict: {body}"
    );
    assert_eq!(
        "delivered", body["outcome"],
        "the stored subscriber is delivered to: {body}"
    );
    assert_eq!(
        1,
        hook.received_requests().await.unwrap_or_default().len(),
        "the mock received the test delivery",
    );
}

const HOOK_URL: &str = "https://hooks.example.com/cider";

async fn create_subscriber_with_bearer(api: &AdminApi) -> i64 {
    let mut body = subscriber_body("ops", HOOK_URL);
    body["bearer"] = json!("hook-secret");
    let (status, created) = api.request("POST", "/api/webhooks", Some(body)).await;
    assert_eq!(StatusCode::CREATED, status, "create failed: {created}");
    created["id"]
        .as_i64()
        .expect("created subscriber carries an id")
}

async fn stored_subscriber(storage: &Storage, id: i64) -> cider_storage::SubscriberRecord {
    storage
        .subscribers()
        .by_id(id)
        .await
        .expect("read hook")
        .expect("hook exists")
}

#[tokio::test]
async fn a_blank_bearer_in_a_webhook_patch_keeps_the_stored_bearer() {
    let h = serve(false).await;
    let id = create_subscriber_with_bearer(&h).await;

    let (status, body) = h
        .request(
            "PATCH",
            &format!("/api/webhooks/{id}"),
            Some(json!({"bearer": ""})),
        )
        .await;

    assert_eq!(
        (StatusCode::OK, Some("hook-secret".to_owned())),
        (status, stored_subscriber(&h.storage, id).await.bearer),
        "an empty bearer field must never blank the stored token: {body}",
    );
}

#[tokio::test]
async fn moving_a_webhook_to_another_url_without_its_bearer_is_refused() {
    let h = serve(false).await;
    let id = create_subscriber_with_bearer(&h).await;

    let (status, body) = h
        .request(
            "PATCH",
            &format!("/api/webhooks/{id}"),
            Some(json!({"url": "https://elsewhere.example.com/cider"})),
        )
        .await;

    assert_eq!(
        (StatusCode::BAD_REQUEST, HOOK_URL.to_owned()),
        (status, stored_subscriber(&h.storage, id).await.url),
        "the stored bearer must not ride to a new URL the request did not re-authorise: \
         {body}",
    );
}

#[tokio::test]
async fn moving_a_webhook_answers_each_bearer_case() {
    let refused = || {
        (
            StatusCode::BAD_REQUEST,
            Some(json!({
                "code": "bad_request",
                "message": "supply the webhook bearer when changing the URL",
            })),
        )
    };
    let accepted = || (StatusCode::OK, None);
    let elsewhere = "https://elsewhere.example.com/cider";
    let cases = [
        ("bearer omitted", true, json!({"url": elsewhere}), refused()),
        (
            "a blank bearer",
            true,
            json!({"url": elsewhere, "bearer": "  "}),
            refused(),
        ),
        (
            "a new bearer",
            true,
            json!({"url": elsewhere, "bearer": "fresh-secret"}),
            accepted(),
        ),
        (
            "a null bearer",
            true,
            json!({"url": elsewhere, "bearer": null}),
            refused(),
        ),
        (
            "no stored bearer",
            false,
            json!({"url": elsewhere}),
            accepted(),
        ),
    ];
    for (case, with_bearer, body, expected) in cases {
        let h = serve(false).await;
        let id = if with_bearer {
            create_subscriber_with_bearer(&h).await
        } else {
            create_subscriber(&h, "plain", HOOK_URL).await
        };

        let (status, answer) = h
            .request("PATCH", &format!("/api/webhooks/{id}"), Some(body))
            .await;

        assert_eq!(
            expected,
            (
                status,
                (status == StatusCode::BAD_REQUEST).then(|| answer.clone())
            ),
            "{case}: {answer}",
        );
    }
}
