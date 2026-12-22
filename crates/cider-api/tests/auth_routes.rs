#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::net::SocketAddr;

use cider_api::test_util::{self, bearer, cookie, now};
use cider_api::{RouterDeps, TrustConfig, build_router};
use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::session::SessionStore;
use cider_common::config::CookieSecureMode;
use cider_core::Role;
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{KEY_OWNER_PASSWORD_HASH, SqliteSessionStore, Storage};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::SET_COOKIE;
use axum::http::{Request, StatusCode, header};

const MATRIX_LAYERS: [MatrixLayer; 4] = [
    MatrixLayer {
        name: "require_session",
        read: "/api/me/sessions",
        csrf_guarded: Some(("POST", "/api/me/sessions/sign-out-others")),
    },
    MatrixLayer {
        name: "require_session+require_admin",
        read: "/api/users",
        csrf_guarded: Some(("POST", "/api/users")),
    },
    MatrixLayer {
        name: "require_either",
        read: "/api/me",
        csrf_guarded: None,
    },
    MatrixLayer {
        name: "require_admin_either",
        read: "/api/activity",
        csrf_guarded: Some(("POST", "/api/root-folders")),
    },
];

struct Harness {
    router: axum::Router,
    storage: Storage,
    // The TCP peer address injected as `ConnectInfo<SocketAddr>` on every request the harness sends — the trusted-proxy / cookie-scheme logic keys on it, so tests choose it per surface.
    peer: SocketAddr,
    bootstrap_token: String,
    _dir: TempDir,
}

struct MatrixLayer {
    name: &'static str,
    read: &'static str,
    csrf_guarded: Option<(&'static str, &'static str)>,
}

struct MatrixCredentials {
    admin_key: String,
    user_key: String,
    unmatched_key: String,
    orphan_key: String,
    admin_session: (String, String),
    user_session: String,
    expired_session: String,
    orphan_session: String,
}

fn untrusted_peer() -> SocketAddr {
    "192.168.1.50:40000".parse().expect("peer addr")
}

fn trusted_peer() -> SocketAddr {
    "10.0.0.1:5000".parse().expect("peer addr")
}

fn no_trust() -> TrustConfig {
    TrustConfig::new(Vec::new(), CookieSecureMode::Auto).expect("trust config")
}

fn trust_with(proxies: &[&str], cookie_secure: CookieSecureMode) -> TrustConfig {
    TrustConfig::new(
        proxies.iter().map(|s| (*s).to_owned()).collect(),
        cookie_secure,
    )
    .expect("trust config")
}

fn cookie_has_secure(set_cookie: &str) -> bool {
    set_cookie
        .split(';')
        .map(str::trim)
        .any(|attr| attr.eq_ignore_ascii_case("Secure"))
}

async fn harness() -> Harness {
    harness_with(untrusted_peer(), no_trust()).await
}

async fn harness_with(peer: SocketAddr, trust: TrustConfig) -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let (router, token) = build_router(RouterDeps {
        trust,
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        storage,
        peer,
        bootstrap_token: token.to_string(),
        _dir: dir,
    }
}

impl Harness {
    async fn seed_user(&self, username: &str, password: &str, role: Role) -> i64 {
        test_util::seed_user(&self.storage, username, password, role).await
    }

    async fn seed_session(&self, user_id: i64) -> (String, String) {
        self.seed_session_from(user_id, None).await
    }

    async fn seed_session_from(&self, user_id: i64, user_agent: Option<&str>) -> (String, String) {
        let store = SqliteSessionStore::new(self.storage.pool().clone());
        let s = store
            .create_session(user_id, 86_400, now(), user_agent.map(str::to_owned), None)
            .await
            .expect("session");
        (s.id, s.csrf_token)
    }

    async fn session_handles(&self, session_id: &str) -> Vec<String> {
        let (status, body) = self
            .send("GET", "/api/me/sessions", &[cookie(session_id)], None)
            .await;
        assert_eq!(StatusCode::OK, status, "listing sessions: {body}");
        body.as_array()
            .expect("a session list")
            .iter()
            .map(|view| view["handle"].as_str().expect("a handle").to_owned())
            .collect()
    }

    async fn seed_key(&self, user_id: i64) -> String {
        test_util::seed_key(&self.storage, user_id).await
    }

    async fn seed_key_ignoring_role(&self, user_id: i64) -> String {
        let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
        cider_test_support::fault::insert_api_key_ignoring_role(
            &self.storage,
            user_id,
            &key.key_hash,
            &key.prefix,
            now(),
        )
        .await;
        key.plaintext.to_string()
    }

    fn build_request(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> Request<Body> {
        let mut request = test_util::json_request(method, uri, headers, body);
        request.extensions_mut().insert(ConnectInfo(self.peer));
        request
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        test_util::respond(&self.router, self.build_request(method, uri, headers, body)).await
    }

    async fn send_cookies(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&'static str, String)],
        body: Option<Value>,
    ) -> (StatusCode, Vec<String>) {
        let request = self.build_request(method, uri, headers, body);
        let resp = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = resp.status();
        let cookies = resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect();
        (status, cookies)
    }
}

#[tokio::test]
async fn login_with_valid_credentials_sets_a_session_cookie() {
    let h = harness().await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "correct horse"})),
        )
        .await;
    assert_eq!(
        StatusCode::OK,
        status,
        "valid credentials must authenticate"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn login_with_a_wrong_password_is_401() {
    let h = harness().await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "wrong"})),
        )
        .await;
    assert_eq!(StatusCode::UNAUTHORIZED, status);
    h.storage.close().await;
}

#[tokio::test]
async fn login_unknown_user_and_wrong_password_return_identical_401() {
    let h = harness().await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let (unknown, unknown_body) = h
        .send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "ghost", "password": "correct horse"})),
        )
        .await;
    let (wrong, wrong_body) = h
        .send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "wrong"})),
        )
        .await;
    assert_eq!(
        (unknown, unknown_body),
        (wrong, wrong_body),
        "an unknown user must be indistinguishable from a wrong password",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn login_on_a_no_login_account_answers_the_unknown_user_401() {
    let h = harness().await;
    for (username, sentinel, role) in [
        ("apikey-admin", KEY_OWNER_PASSWORD_HASH, Role::Admin),
        ("plex-household", "!plex-migrated-no-login", Role::User),
    ] {
        h.storage
            .users()
            .create(username, sentinel, role, now())
            .await
            .expect("a no-login account is created");
    }
    let mut answers = Vec::new();
    for username in ["ghost", "apikey-admin", "plex-household"] {
        answers.push(
            h.send(
                "POST",
                "/api/login",
                &[],
                Some(json!({"username": username, "password": "guess"})),
            )
            .await,
        );
    }

    let unknown = answers[0].clone();
    assert_eq!(
        vec![unknown.clone(), unknown],
        answers[1..].to_vec(),
        "a no-login account must answer exactly as an unknown username",
    );
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        answers[0].0,
        "the answer is a 401"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn login_rate_limits_after_repeated_failures() {
    let h = harness().await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let mut last = StatusCode::OK;
    for _ in 0..8 {
        (last, _) = h
            .send(
                "POST",
                "/api/login",
                &[],
                Some(json!({"username": "op", "password": "wrong"})),
            )
            .await;
    }
    assert_eq!(
        StatusCode::TOO_MANY_REQUESTS,
        last,
        "repeated failures from one caller must eventually rate-limit",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_rate_limited_login_says_when_to_retry() {
    let h = harness().await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    for _ in 0..6 {
        h.send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "wrong"})),
        )
        .await;
    }

    let response = h
        .router
        .clone()
        .oneshot(h.build_request(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "correct horse"})),
        ))
        .await
        .expect("response");
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let in_body = body["retry_after_secs"].as_i64();

    assert_eq!(
        (StatusCode::TOO_MANY_REQUESTS, json!("rate_limited"), true),
        (
            status,
            body["code"].clone(),
            retry_after.is_some_and(|secs| (1..=60).contains(&secs)) && retry_after == in_body,
        ),
        "a 429 names the seconds to wait in its Retry-After header and its body; header \
         {retry_after:?}, body {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn spoofed_forwarded_for_from_an_untrusted_peer_shares_one_bucket() {
    // No trusted proxies: `X-Forwarded-For` is client-controlled noise, so the
    // throttle keys on the TCP peer. Two spoofed "clients" from one untrusted
    // peer therefore collapse onto one bucket, and the lockout engages at the
    // same combined count as a single client would. Keying on the header (the
    // old behaviour) would mint a fresh bucket per spoofed value and never lock.
    let h = harness_with(untrusted_peer(), no_trust()).await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let mut last = StatusCode::OK;
    for i in 0..8 {
        last = h
            .send(
                "POST",
                "/api/login",
                &[("x-forwarded-for", format!("203.0.113.{}", 10 + (i % 2)))],
                Some(json!({"username": "op", "password": "wrong"})),
            )
            .await
            .0;
    }
    assert_eq!(
        StatusCode::TOO_MANY_REQUESTS,
        last,
        "spoofed X-Forwarded-For from one untrusted peer must share a single bucket",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn distinct_forwarded_clients_behind_a_trusted_proxy_get_separate_buckets() {
    // Behind a trusted proxy the forwarded client IP is authoritative, so two
    // distinct clients get distinct buckets. Alternating them over the same 8
    // failed logins that lock out a shared bucket leaves each client at 4
    // failures — under the free allowance — so no lockout engages.
    let h = harness_with(
        trusted_peer(),
        trust_with(&["10.0.0.0/8"], CookieSecureMode::Auto),
    )
    .await;
    h.seed_user("op", "correct horse", Role::Admin).await;
    let mut last = StatusCode::OK;
    for i in 0..8 {
        last = h
            .send(
                "POST",
                "/api/login",
                &[("x-forwarded-for", format!("203.0.113.{}", 10 + (i % 2)))],
                Some(json!({"username": "op", "password": "wrong"})),
            )
            .await
            .0;
    }
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        last,
        "two distinct forwarded clients behind a trusted proxy must not share a bucket",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn plain_http_bootstrap_and_login_cookies_lack_secure() {
    let h = harness_with(untrusted_peer(), no_trust()).await;
    let (bootstrap_status, mut cookies) = h
        .send_cookies(
            "POST",
            "/api/bootstrap",
            &[],
            Some(json!({"username": "op", "password": "pw", "token": h.bootstrap_token.clone()})),
        )
        .await;
    assert_eq!(
        StatusCode::CREATED,
        bootstrap_status,
        "first-run bootstrap must succeed"
    );
    let (login_status, login_cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, login_status, "login must succeed");
    cookies.extend(login_cookies);
    assert!(
        cookies.len() >= 4 && cookies.iter().all(|c| !cookie_has_secure(c)),
        "with no trusted proxy the session + csrf cookies of both surfaces must omit Secure: {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn forwarded_https_from_a_trusted_peer_sets_secure() {
    let h = harness_with(
        trusted_peer(),
        trust_with(&["10.0.0.0/8"], CookieSecureMode::Auto),
    )
    .await;
    h.seed_user("op", "pw", Role::Admin).await;
    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[("x-forwarded-proto", "https".to_owned())],
            Some(json!({"username": "op", "password": "pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        cookies.len() >= 2 && cookies.iter().all(|c| cookie_has_secure(c)),
        "forwarded https from a trusted peer must set Secure on both cookies: {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn forwarded_https_from_an_untrusted_peer_omits_secure() {
    let h = harness_with(untrusted_peer(), no_trust()).await;
    h.seed_user("op", "pw", Role::Admin).await;
    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[("x-forwarded-proto", "https".to_owned())],
            Some(json!({"username": "op", "password": "pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        cookies.len() >= 2 && cookies.iter().all(|c| !cookie_has_secure(c)),
        "a forwarded scheme from an untrusted peer must be ignored, leaving no Secure: {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn cookie_secure_always_forces_secure_on_plain_http() {
    let h = harness_with(untrusted_peer(), trust_with(&[], CookieSecureMode::Always)).await;
    h.seed_user("op", "pw", Role::Admin).await;
    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "op", "password": "pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        cookies.len() >= 2 && cookies.iter().all(|c| cookie_has_secure(c)),
        "cookie_secure=always must set Secure even on an untrusted plain-http peer: {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn cookie_secure_never_omits_secure_on_forwarded_https() {
    let h = harness_with(
        trusted_peer(),
        trust_with(&["10.0.0.0/8"], CookieSecureMode::Never),
    )
    .await;
    h.seed_user("op", "pw", Role::Admin).await;
    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[("x-forwarded-proto", "https".to_owned())],
            Some(json!({"username": "op", "password": "pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(
        cookies.len() >= 2 && cookies.iter().all(|c| !cookie_has_secure(c)),
        "cookie_secure=never must omit Secure even behind a trusted https proxy: {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn real_bind_plain_http_login_cookies_lack_secure() {
    // Proves the production wiring end-to-end: a router served with
    // `into_make_service_with_connect_info::<SocketAddr>()` over a real loopback
    // socket, so the peer address is the genuine connecting IP (loopback, hence
    // untrusted with no trust config) rather than an injected extension.
    let h = harness_with(untrusted_peer(), no_trust()).await;
    h.seed_user("op", "pw", Role::Admin).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = h.router.clone();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{addr}/api/login"))
        .json(&json!({"username": "op", "password": "pw"}))
        .send()
        .await
        .expect("login response");
    assert_eq!(
        200,
        resp.status().as_u16(),
        "login over real loopback succeeds"
    );
    let any_secure = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .any(|v| v.to_str().is_ok_and(cookie_has_secure));
    assert!(
        !any_secure,
        "cookies set over a real plain-http loopback connection must omit Secure",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn logout_with_csrf_clears_the_session_cookie() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(uid).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/logout",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status, "a CSRF-valid logout must succeed");
    h.storage.close().await;
}

#[tokio::test]
async fn logout_without_csrf_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("op", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h.send("POST", "/api/logout", &[cookie(&sid)], None).await;
    assert_eq!(StatusCode::FORBIDDEN, status, "logout must require CSRF");
    h.storage.close().await;
}

#[tokio::test]
async fn bootstrap_status_is_needed_with_only_a_sentinel_admin() {
    let h = harness().await;
    // Soak state: an admin whose password_hash is a non-argon2 sentinel ("!").
    h.storage
        .users()
        .create("admin", "!seed", Role::Admin, now())
        .await
        .expect("sentinel admin");
    let (status, body) = h.send("GET", "/api/bootstrap/status", &[], None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        json!(true),
        body["needed"],
        "a sentinel-only admin leaves the bootstrap gate open",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn bootstrap_status_is_closed_once_a_real_admin_exists() {
    let h = harness().await;
    h.seed_user("admin", "pw", Role::Admin).await;
    let (status, body) = h.send("GET", "/api/bootstrap/status", &[], None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        json!(false),
        body["needed"],
        "a real argon2 admin closes the bootstrap gate",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn bootstrap_rejects_a_wrong_token_even_while_open() {
    let h = harness().await;
    h.storage
        .users()
        .create("admin", "!seed", Role::Admin, now())
        .await
        .expect("sentinel admin");
    let (status, body) = h
        .send(
            "POST",
            "/api/bootstrap",
            &[],
            Some(json!({"username": "admin", "password": "pw", "token": "not-the-token"})),
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a wrong one-time token must 403 even while the gate is open",
    );
    assert_ne!(
        json!("admin_exists"),
        body["code"],
        "a wrong-token 403 must stay generic — no discriminator that would out a closed gate",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn bootstrap_creates_no_admin_without_a_name_or_a_password() {
    let h = harness().await;
    for (username, password) in [("", "pw"), ("  ", "pw"), ("op", "")] {
        let (status, body) = h
            .send(
                "POST",
                "/api/bootstrap",
                &[],
                Some(json!({
                    "username": username,
                    "password": password,
                    "token": h.bootstrap_token.clone(),
                })),
            )
            .await;
        assert_eq!(
            (StatusCode::BAD_REQUEST, json!("bad_request")),
            (status, body["code"].clone()),
            "username {username:?}, password {password:?}",
        );
    }
    assert!(
        !h.storage
            .users()
            .credentialed_admin_exists()
            .await
            .expect("read the users"),
        "the first run stays open",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn bootstrap_when_admin_exists_carries_the_admin_exists_discriminator() {
    let h = harness().await;
    h.seed_user("admin", "pw", Role::Admin).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/bootstrap",
            &[],
            Some(json!({
                "username": "second",
                "password": "pw",
                "token": h.bootstrap_token.clone(),
            })),
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "bootstrap is permanently closed once a real admin exists",
    );
    assert_eq!(
        json!("admin_exists"),
        body["code"],
        "the admin-exists 403 must carry the machine-readable discriminator",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn minting_a_key_for_a_user_tier_account_is_rejected() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let target = h.seed_user("bob", "pw", Role::User).await;
    let (status, body) = h
        .send(
            "POST",
            &format!("/api/users/{target}/keys"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"name": "bob-key"})),
        )
        .await;
    let keys = h
        .storage
        .api_keys()
        .list_for_user(target)
        .await
        .expect("keys");
    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({
                "code": "bad_request",
                "message": "api keys are admin-only: the target account is not an admin",
            }),
            Vec::new(),
        ),
        (status, body, keys),
        "api keys are admin-only: a user-tier target is rejected and gets no key",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn minting_a_key_with_a_scope_field_fails_loud() {
    // The mint only issues full-access keys; a body carrying a read-only /
    // scope field must be rejected, never silently answered with a full key.
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let (status, _body) = h
        .send(
            "POST",
            &format!("/api/users/{admin}/keys"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"name": "restricted", "read_only": true})),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a read-only key request must fail loud, not mint a full-access key",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn creating_a_root_folder_with_a_relative_path_is_rejected() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/root-folders",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"path": "not-an-absolute-path", "media_type": "movies"})),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a relative root-folder path must be a 400, not a persisted row",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn changing_password_revokes_the_old_session() {
    let h = harness().await;
    let uid = h.seed_user("op", "old-pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(uid).await;
    let (change_status, _b) = h
        .send(
            "POST",
            "/api/me/password",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"current_password": "old-pw", "new_password": "new-pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, change_status, "a valid change must succeed");
    // The old session cookie must no longer authenticate.
    let (after, _b) = h.send("GET", "/api/me", &[cookie(&sid)], None).await;
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        after,
        "a password change must revoke every prior session",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn password_change_without_csrf_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("op", "old-pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/me/password",
            &[cookie(&sid)],
            Some(json!({"current_password": "old-pw", "new_password": "new-pw"})),
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "a password change must require CSRF",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_mutation_via_a_user_tier_key_is_forbidden() {
    let h = harness().await;
    let uid = h.seed_user("bob", "pw", Role::User).await;
    let key = h.seed_key_ignoring_role(uid).await;
    let (status, _body) = h
        .send(
            "DELETE",
            "/api/movies/1",
            &[("authorization", format!("Bearer {key}"))],
            None,
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        status,
        "an /api mutation via a user-tier key must be 403, not reach the handler",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn admin_crud_requires_csrf() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;

    // Without the session-bound CSRF header a state-changing admin call is
    // rejected (a forged cross-site POST could otherwise mint an admin).
    let (no_csrf, _b) = h
        .send(
            "POST",
            "/api/users",
            &[cookie(&sid)],
            Some(json!({"username": "eve", "password": "pw", "role": "user"})),
        )
        .await;
    assert_eq!(
        StatusCode::FORBIDDEN,
        no_csrf,
        "admin CRUD must require CSRF, like logout / password change",
    );

    // With the correct header it succeeds.
    let (with_csrf, _b) = h
        .send(
            "POST",
            "/api/users",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"username": "eve", "password": "pw", "role": "user"})),
        )
        .await;
    assert_eq!(
        StatusCode::CREATED,
        with_csrf,
        "a CSRF-valid admin create succeeds",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_admin_creates_lists_and_deletes_a_user() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;

    let (create_status, body) = h
        .send(
            "POST",
            "/api/users",
            &[cookie(&sid), ("x-csrf-token", csrf.clone())],
            Some(json!({"username": "carol", "password": "carol-pw", "role": "user"})),
        )
        .await;
    assert_eq!(
        StatusCode::CREATED,
        create_status,
        "admin may create a user"
    );
    assert_eq!(json!("carol"), body["username"]);
    assert_eq!(json!("user"), body["role"]);
    let carol_id = body["id"].as_i64().expect("created id");

    let (_list_status, list) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    let listed_carol = list
        .as_array()
        .expect("array")
        .iter()
        .any(|u| u["username"] == json!("carol"));
    assert!(listed_carol, "the new user is listed");

    let (delete_status, _b) = h
        .send(
            "DELETE",
            &format!("/api/users/{carol_id}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            None,
        )
        .await;
    assert_eq!(
        StatusCode::NO_CONTENT,
        delete_status,
        "admin may delete a user"
    );

    let (_after_status, after) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    let still_there = after
        .as_array()
        .expect("array")
        .iter()
        .any(|u| u["username"] == json!("carol"));
    assert!(!still_there, "the deleted user is gone");
    h.storage.close().await;
}

#[tokio::test]
async fn an_admin_updates_a_user_role_and_username() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let bob = h.seed_user("bob", "pw", Role::User).await;

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{bob}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"role": "admin", "username": "bobby"})),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "admin may update a user");
    assert_eq!(json!("admin"), body["role"]);
    assert_eq!(json!("bobby"), body["username"]);
    h.storage.close().await;
}

#[tokio::test]
async fn no_account_is_created_or_renamed_without_a_name() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let bob = h.seed_user("bob", "pw", Role::User).await;

    for username in ["", "  "] {
        for (method, uri, body) in [
            (
                "POST",
                "/api/users".to_owned(),
                json!({"username": username, "password": "pw", "role": "user"}),
            ),
            (
                "PATCH",
                format!("/api/users/{bob}"),
                json!({"username": username, "role": "admin"}),
            ),
        ] {
            let (status, body) = h
                .send(
                    method,
                    &uri,
                    &[cookie(&sid), ("x-csrf-token", csrf.clone())],
                    Some(body),
                )
                .await;
            assert_eq!(
                (
                    StatusCode::BAD_REQUEST,
                    json!({"code": "bad_request", "message": "username must not be empty"}),
                ),
                (status, body),
                "{method} {uri} with {username:?}",
            );
        }
    }
    let (_, users) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    let accounts: Vec<_> = users
        .as_array()
        .expect("array")
        .iter()
        .map(|user| (user["username"].clone(), user["role"].clone()))
        .collect();
    assert_eq!(
        vec![
            (json!("admin"), json!("admin")),
            (json!("bob"), json!("user"))
        ],
        accounts,
        "a refused change changes nothing",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_admin_can_toggle_auto_approve_and_it_round_trips() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let bob = h.seed_user("bob", "pw", Role::User).await;

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{bob}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"auto_approve": true})),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "admin may toggle auto_approve");
    assert_eq!(
        json!(true),
        body["auto_approve"],
        "the updated view must reflect the toggled auto_approve",
    );

    // Round-trips on the list projection.
    let (_list_status, list) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    let bobs_auto_approve = list
        .as_array()
        .expect("array")
        .iter()
        .find(|u| u["id"] == json!(bob))
        .map(|u| u["auto_approve"].clone());
    assert_eq!(
        Some(json!(true)),
        bobs_auto_approve,
        "GET /api/users must expose the persisted auto_approve",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn updating_a_users_password_revokes_their_sessions() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (admin_sid, admin_csrf) = h.seed_session(admin).await;
    let dave = h.seed_user("dave", "old-pw", Role::Admin).await;
    let (dave_sid, _dc) = h.seed_session(dave).await;

    // Dave's session works before the reset.
    let (before, _b) = h.send("GET", "/api/me", &[cookie(&dave_sid)], None).await;
    assert_eq!(StatusCode::OK, before, "dave's session is live pre-reset");

    let (reset, _b) = h
        .send(
            "PATCH",
            &format!("/api/users/{dave}"),
            &[cookie(&admin_sid), ("x-csrf-token", admin_csrf)],
            Some(json!({"password": "new-pw"})),
        )
        .await;
    assert_eq!(StatusCode::OK, reset, "admin resets dave's password");

    let (after, _b) = h.send("GET", "/api/me", &[cookie(&dave_sid)], None).await;
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        after,
        "an admin password reset revokes the target's sessions",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn creating_a_user_with_an_unknown_role_is_400() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/users",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"username": "x", "password": "pw", "role": "superuser"})),
        )
        .await;
    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!("role must be `admin` or `user`")
        ),
        (status, body["message"].clone()),
        "a role outside admin/user must be rejected, naming the two roles",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn patching_a_user_with_an_unknown_role_is_400() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let guest = h.seed_user("guest", "pw", Role::User).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{guest}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"role": "root"})),
        )
        .await;
    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!("role must be `admin` or `user`")
        ),
        (status, body["message"].clone()),
        "a role outside admin/user must be rejected, naming the two roles",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_user_tier_session_cannot_mutate_users() {
    let h = harness().await;
    let uid = h.seed_user("bob", "pw", Role::User).await;
    let (sid, _csrf) = h.seed_session(uid).await;
    for (method, uri, body) in [
        (
            "POST",
            "/api/users".to_owned(),
            Some(json!({"username":"z","password":"pw","role":"user"})),
        ),
        (
            "PATCH",
            format!("/api/users/{uid}"),
            Some(json!({"role": "admin"})),
        ),
        ("DELETE", format!("/api/users/{uid}"), None),
    ] {
        let (status, _b) = h.send(method, &uri, &[cookie(&sid)], body).await;
        assert_eq!(
            StatusCode::FORBIDDEN,
            status,
            "a user-tier session must be 403 on {method} {uri}",
        );
    }
    h.storage.close().await;
}

#[tokio::test]
async fn an_admin_lists_a_users_keys_without_key_material() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(admin).await;
    let target = h.seed_user("ops", "pw", Role::Admin).await;
    h.seed_key(target).await;
    let stored = h
        .storage
        .api_keys()
        .list_for_user(target)
        .await
        .expect("stored keys");

    let (status, body) = h
        .send(
            "GET",
            &format!("/api/users/{target}/keys"),
            &[cookie(&sid)],
            None,
        )
        .await;
    assert_eq!(StatusCode::OK, status, "an admin may list a user's keys");
    assert_eq!(
        json!([{
            "id": stored[0].id,
            "name": "k",
            "prefix": stored[0].prefix,
            "created_at": stored[0].created_at,
            "last_used_at": null,
        }]),
        body,
        "the list carries id, name, prefix and timestamps, never the hash",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn listing_the_keys_of_an_unknown_user_is_404() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(admin).await;
    let (status, _body) = h
        .send("GET", "/api/users/9999/keys", &[cookie(&sid)], None)
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status, "an unknown account is 404");
    h.storage.close().await;
}

#[tokio::test]
async fn a_revoked_key_stops_authenticating() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let target = h.seed_user("ops", "pw", Role::Admin).await;
    let key = h.seed_key(target).await;
    let key_id = h
        .storage
        .api_keys()
        .list_for_user(target)
        .await
        .expect("stored keys")[0]
        .id;
    let bearer = || ("authorization", format!("Bearer {key}"));
    let (before, _b) = h.send("GET", "/api/me", &[bearer()], None).await;
    assert_eq!(
        StatusCode::OK,
        before,
        "the key authenticates before revoke"
    );

    let (status, _body) = h
        .send(
            "DELETE",
            &format!("/api/users/{target}/keys/{key_id}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            None,
        )
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status, "an admin may revoke a key");

    let (after, _b) = h.send("GET", "/api/me", &[bearer()], None).await;
    assert_eq!(
        StatusCode::UNAUTHORIZED,
        after,
        "a revoked key must stop authenticating at once",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn revoking_a_key_through_another_user_is_404_and_keeps_it() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let owner = h.seed_user("ops", "pw", Role::Admin).await;
    let other = h.seed_user("other", "pw", Role::Admin).await;
    h.seed_key(owner).await;
    let keys = h.storage.api_keys();
    let key_id = keys.list_for_user(owner).await.expect("stored keys")[0].id;

    let (status, _body) = h
        .send(
            "DELETE",
            &format!("/api/users/{other}/keys/{key_id}"),
            &[cookie(&sid), ("x-csrf-token", csrf.clone())],
            None,
        )
        .await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "a key owned by another user is indistinguishable from an absent one",
    );
    assert_eq!(
        1,
        keys.list_for_user(owner).await.expect("keys after").len(),
        "the owner's key survives a cross-user revoke",
    );

    let (absent, _body) = h
        .send(
            "DELETE",
            &format!("/api/users/{owner}/keys/9999"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            None,
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, absent, "an absent key is 404");
    h.storage.close().await;
}

#[tokio::test]
async fn revoking_a_key_requires_csrf() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, _csrf) = h.seed_session(admin).await;
    h.seed_key(admin).await;
    let keys = h.storage.api_keys();
    let key_id = keys.list_for_user(admin).await.expect("stored keys")[0].id;

    let (status, _body) = h
        .send(
            "DELETE",
            &format!("/api/users/{admin}/keys/{key_id}"),
            &[cookie(&sid)],
            None,
        )
        .await;
    assert_eq!(StatusCode::FORBIDDEN, status, "a revoke must require CSRF");
    assert_eq!(
        1,
        keys.list_for_user(admin).await.expect("keys after").len(),
        "a CSRF-less revoke leaves the key in place",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_user_tier_session_cannot_list_or_revoke_keys() {
    let h = harness().await;
    let owner = h.seed_user("ops", "pw", Role::Admin).await;
    h.seed_key(owner).await;
    let key_id = h
        .storage
        .api_keys()
        .list_for_user(owner)
        .await
        .expect("stored keys")[0]
        .id;
    let uid = h.seed_user("bob", "pw", Role::User).await;
    let (sid, csrf) = h.seed_session(uid).await;
    for (method, uri) in [
        ("GET", format!("/api/users/{owner}/keys")),
        ("DELETE", format!("/api/users/{owner}/keys/{key_id}")),
    ] {
        let (status, _b) = h
            .send(
                method,
                &uri,
                &[cookie(&sid), ("x-csrf-token", csrf.clone())],
                None,
            )
            .await;
        assert_eq!(
            StatusCode::FORBIDDEN,
            status,
            "a user-tier session must be 403 on {method} {uri}",
        );
    }
    assert_eq!(
        1,
        h.storage
            .api_keys()
            .list_for_user(owner)
            .await
            .expect("keys after")
            .len(),
        "a user-tier revoke leaves the key in place",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn user_views_carry_the_owned_key_count() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let ops = h.seed_user("ops", "pw", Role::Admin).await;
    h.seed_key(ops).await;
    h.seed_key(ops).await;

    let (list_status, list) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    assert_eq!(StatusCode::OK, list_status, "an admin lists the accounts");
    let counts: Vec<(i64, i64)> = list
        .as_array()
        .expect("array")
        .iter()
        .map(|u| {
            (
                u["id"].as_i64().expect("id"),
                u["api_key_count"].as_i64().expect("api_key_count"),
            )
        })
        .filter(|(id, _count)| [admin, ops].contains(id))
        .collect();
    assert_eq!(
        vec![(admin, 0), (ops, 2)],
        counts,
        "GET /api/users names each account's key count",
    );

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{ops}"),
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"auto_approve": true})),
        )
        .await;
    assert_eq!(StatusCode::OK, status, "admin may update a user");
    assert_eq!(
        json!(2),
        body["api_key_count"],
        "the updated view carries the key count too",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn user_views_mark_only_the_key_owners_as_service_accounts() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let household = h
        .storage
        .users()
        .create(
            "plex-household",
            "!plex-migrated-no-login",
            Role::User,
            now(),
        )
        .await
        .expect("a migrated household member is created")
        .id;
    let machine = h
        .storage
        .users()
        .create("apikey-admin", KEY_OWNER_PASSWORD_HASH, Role::Admin, now())
        .await
        .expect("a key owner is created")
        .id;

    let (status, list) = h.send("GET", "/api/users", &[cookie(&sid)], None).await;
    assert_eq!(StatusCode::OK, status, "an admin lists the accounts");
    let service: Vec<(i64, bool)> = list
        .as_array()
        .expect("the users list is an array")
        .iter()
        .map(|u| {
            (
                u["id"].as_i64().expect("each user view has an id"),
                u["service_account"]
                    .as_bool()
                    .expect("each user view says whether it is a service account"),
            )
        })
        .collect();
    assert_eq!(
        vec![(admin, false), (household, false), (machine, true)],
        service,
        "only the API-key owner is a service account",
    );

    let (created_status, created) = h
        .send(
            "POST",
            "/api/users",
            &[cookie(&sid), ("x-csrf-token", csrf)],
            Some(json!({"username": "alex", "password": "pw", "role": "user"})),
        )
        .await;
    assert_eq!(
        StatusCode::CREATED,
        created_status,
        "admin may create a user"
    );
    assert_eq!(
        json!(false),
        created["service_account"],
        "a created account is not a service account"
    );
    h.storage.close().await;
}

const SESSION_LIFETIME_SECS: i64 = 30 * 24 * 60 * 60;

fn session_headers(session_id: &str, csrf: &str) -> Vec<(&'static str, String)> {
    vec![cookie(session_id), ("x-csrf-token", csrf.to_owned())]
}

#[tokio::test]
async fn login_cookies_last_as_long_as_the_session() {
    let h = harness().await;
    h.seed_user("ivan", "correct horse", Role::Admin).await;

    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[],
            Some(json!({"username": "ivan", "password": "correct horse"})),
        )
        .await;

    let max_age = format!("Max-Age={SESSION_LIFETIME_SECS}");
    let lasting: Vec<bool> = ["cider_session=", "cider_csrf="]
        .iter()
        .map(|name| {
            cookies
                .iter()
                .any(|cookie| cookie.starts_with(name) && cookie.contains(&max_age))
        })
        .collect();
    assert_eq!(
        (StatusCode::OK, vec![true, true]),
        (status, lasting),
        "both login cookies must carry {max_age} so the session outlives a browser restart; \
         got {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn logging_in_with_an_existing_session_cookie_revokes_that_session() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (presented, _csrf) = h.seed_session(ivan).await;

    let (login, _) = h
        .send(
            "POST",
            "/api/login",
            &[cookie(&presented)],
            Some(json!({"username": "ivan", "password": "correct horse"})),
        )
        .await;
    let (old_cookie, _) = h.send("GET", "/api/me", &[cookie(&presented)], None).await;

    assert_eq!(
        (StatusCode::OK, StatusCode::UNAUTHORIZED),
        (login, old_cookie),
        "a login must revoke the session id the browser presented",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn demoting_the_last_admin_is_refused_with_409() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (session, csrf) = h.seed_session(ivan).await;

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{ivan}"),
            &session_headers(&session, &csrf),
            Some(json!({"role": "user"})),
        )
        .await;
    let role = h
        .storage
        .users()
        .by_id(ivan)
        .await
        .expect("read user")
        .expect("user exists")
        .role;

    assert_eq!(
        (StatusCode::CONFLICT, Role::Admin),
        (status, role),
        "the instance must keep one admin: {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn demoting_an_admin_who_owns_api_keys_is_refused_with_409_naming_them() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let ops = h.seed_user("ops", "correct horse", Role::Admin).await;
    let (session, csrf) = h.seed_session(ivan).await;
    let mut prefixes = Vec::new();
    for name in ["automation", "backup"] {
        let key = GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY);
        h.storage
            .api_keys()
            .create(ops, name, &key.key_hash, &key.prefix, now())
            .await
            .expect("store key");
        prefixes.push(key.prefix);
    }

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{ops}"),
            &session_headers(&session, &csrf),
            Some(json!({"role": "user"})),
        )
        .await;
    let role = h
        .storage
        .users()
        .by_id(ops)
        .await
        .expect("read user")
        .expect("user exists")
        .role;
    let preflight = cider_storage::migrate::preflight_api_keys_admin_only(h.storage.pool())
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!(format!(
                "revoke the account's API keys before demoting it: 'automation' ({}), 'backup' ({})",
                prefixes[0], prefixes[1],
            )),
            Role::Admin,
            Ok(()),
        ),
        (status, body["message"].clone(), role, preflight),
        "a key owner keeps its role, so the next boot's preflight passes: {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn deleting_the_last_admin_is_refused_with_409() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    h.seed_user("guest", "correct horse", Role::User).await;
    let (session, csrf) = h.seed_session(ivan).await;

    let (status, body) = h
        .send(
            "DELETE",
            &format!("/api/users/{ivan}"),
            &session_headers(&session, &csrf),
            None,
        )
        .await;
    let kept = h
        .storage
        .users()
        .by_id(ivan)
        .await
        .expect("read user")
        .is_some();

    assert_eq!(
        (StatusCode::CONFLICT, true),
        (status, kept),
        "deleting the only admin would reopen the bootstrap gate: {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_user_patch_refused_for_a_taken_username_changes_nothing() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    h.seed_user("maria", "correct horse", Role::Admin).await;
    let guest = h.seed_user("guest", "correct horse", Role::User).await;
    let (session, csrf) = h.seed_session(ivan).await;

    let (status, body) = h
        .send(
            "PATCH",
            &format!("/api/users/{guest}"),
            &session_headers(&session, &csrf),
            Some(json!({"role": "admin", "username": "maria"})),
        )
        .await;
    let role = h
        .storage
        .users()
        .by_id(guest)
        .await
        .expect("read user")
        .expect("user exists")
        .role;

    assert_eq!(
        (StatusCode::CONFLICT, Role::User),
        (status, role),
        "a refused PATCH applies none of its fields: {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_wrong_method_on_an_api_route_answers_the_error_envelope() {
    let h = harness().await;

    let response = h
        .router
        .clone()
        .oneshot(h.build_request("GET", "/api/login", &[], None))
        .await
        .expect("response");
    let status = response.status();
    let allow = response
        .headers()
        .get(header::ALLOW)
        .map(|value| value.to_str().expect("ascii allow").to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);

    assert_eq!(
        (
            StatusCode::METHOD_NOT_ALLOWED,
            json!("method_not_allowed"),
            true,
            Some("POST".to_owned()),
        ),
        (
            status,
            body["code"].clone(),
            body["message"].is_string(),
            allow
        ),
        "a 405 carries the {{code, message}} envelope like every API error and keeps its \
         Allow header; body was {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn my_sessions_list_this_device_first_and_never_carry_a_session_id() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let lily = h.seed_user("lily", "battery staple", Role::User).await;
    let (laptop, _) = h.seed_session_from(ivan, Some("laptop browser")).await;
    let (phone, _) = h.seed_session_from(ivan, Some("phone browser")).await;
    let (theirs, _) = h.seed_session_from(lily, Some("her browser")).await;
    let expired = SqliteSessionStore::new(h.storage.pool().clone())
        .create_session(ivan, 10, now() - 100, Some("old browser".to_owned()), None)
        .await
        .expect("expired session")
        .id;

    let (status, body) = h
        .send("GET", "/api/me/sessions", &[cookie(&phone)], None)
        .await;

    let text = body.to_string();
    let column = |field: &str| -> Vec<Value> {
        body.as_array()
            .map(|views| views.iter().map(|v| v[field].clone()).collect())
            .unwrap_or_default()
    };
    let (agents, current) = (column("user_agent"), column("current"));
    let leaked: Vec<&String> = [&laptop, &phone, &theirs, &expired]
        .into_iter()
        .filter(|id| text.contains(id.as_str()))
        .collect();
    assert_eq!(
        (
            StatusCode::OK,
            vec![json!("phone browser"), json!("laptop browser")],
            vec![json!(true), json!(false)],
            Vec::<&String>::new(),
        ),
        (status, agents, current, leaked),
        "the caller's live sessions, this device first, with no session id; body was {body}",
    );
    let first = &body[0];
    let times_are_set = ["created_at", "last_seen_at", "expires_at"]
        .iter()
        .all(|field| first[*field].as_i64().is_some_and(|at| 0 < at));
    let handle_is_set = first["handle"]
        .as_str()
        .is_some_and(|handle| !handle.is_empty());
    assert!(times_are_set && handle_is_set, "fields missing: {first}");
    h.storage.close().await;
}

#[tokio::test]
async fn my_sessions_need_a_signed_in_session() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let key = h.seed_key(ivan).await;

    let (anonymous, _) = h.send("GET", "/api/me/sessions", &[], None).await;
    let (with_key, _) = h
        .send("GET", "/api/me/sessions", &[("x-api-key", key)], None)
        .await;

    assert_eq!(
        (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED),
        (anonymous, with_key),
        "sessions belong to a signed-in browser, never an api key",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn signing_out_one_of_my_sessions_ends_only_that_session() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (laptop, _) = h.seed_session_from(ivan, Some("laptop browser")).await;
    let (phone, phone_csrf) = h.seed_session_from(ivan, Some("phone browser")).await;
    let laptop_handle = h.session_handles(&phone).await[1].clone();

    let (status, _) = h
        .send(
            "DELETE",
            &format!("/api/me/sessions/{laptop_handle}"),
            &session_headers(&phone, &phone_csrf),
            None,
        )
        .await;
    let (laptop_after, _) = h.send("GET", "/api/me", &[cookie(&laptop)], None).await;
    let (phone_after, _) = h.send("GET", "/api/me", &[cookie(&phone)], None).await;

    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            StatusCode::UNAUTHORIZED,
            StatusCode::OK
        ),
        (status, laptop_after, phone_after),
        "the signed-out session stops authenticating and this device stays signed in",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn another_users_session_handle_answers_not_found_and_keeps_that_session() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let lily = h.seed_user("lily", "battery staple", Role::User).await;
    let (mine, csrf) = h.seed_session_from(ivan, Some("laptop browser")).await;
    let (theirs, _) = h.seed_session_from(lily, Some("her browser")).await;
    let their_handle = h.session_handles(&theirs).await[0].clone();

    let (_, foreign_body) = h
        .send(
            "DELETE",
            &format!("/api/me/sessions/{their_handle}"),
            &session_headers(&mine, &csrf),
            None,
        )
        .await;
    let (unknown, unknown_body) = h
        .send(
            "DELETE",
            "/api/me/sessions/0123456789abcdef0123456789abcdef",
            &session_headers(&mine, &csrf),
            None,
        )
        .await;
    let (theirs_after, _) = h.send("GET", "/api/me", &[cookie(&theirs)], None).await;

    assert_eq!(
        (StatusCode::NOT_FOUND, unknown_body, StatusCode::OK),
        (unknown, foreign_body, theirs_after),
        "another user's handle answers exactly as an unknown one and signs nothing out",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_session_that_ends_before_its_sign_out_answers_as_an_unknown_handle() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    h.seed_session_from(ivan, Some("laptop browser")).await;
    let (phone, csrf) = h.seed_session_from(ivan, Some("phone browser")).await;
    let laptop_handle = h.session_handles(&phone).await[1].clone();
    cider_test_support::fault::skip_deletes(&h.storage, "sessions").await;

    let (status, body) = h
        .send(
            "DELETE",
            &format!("/api/me/sessions/{laptop_handle}"),
            &session_headers(&phone, &csrf),
            None,
        )
        .await;
    let (unknown, unknown_body) = h
        .send(
            "DELETE",
            "/api/me/sessions/0123456789abcdef0123456789abcdef",
            &session_headers(&phone, &csrf),
            None,
        )
        .await;

    assert_eq!(
        (unknown, unknown_body),
        (status, body),
        "a session gone before its delete answers as an unknown handle",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_listed_user_agent_is_cut_to_256_characters() {
    let h = harness().await;
    h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (status, cookies) = h
        .send_cookies(
            "POST",
            "/api/login",
            &[("user-agent", "a".repeat(300))],
            Some(json!({"username": "ivan", "password": "correct horse"})),
        )
        .await;
    let session = cookies
        .iter()
        .find_map(|cookie| cookie.strip_prefix("cider_session="))
        .and_then(|rest| rest.split(';').next())
        .expect("a session cookie")
        .to_owned();

    let (_, body) = h
        .send("GET", "/api/me/sessions", &[cookie(&session)], None)
        .await;

    assert_eq!(
        (StatusCode::OK, Some(256)),
        (
            status,
            body[0]["user_agent"]
                .as_str()
                .map(|agent| agent.chars().count()),
        ),
        "login stores at most 256 characters of the User-Agent; body was {body}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn signing_out_this_device_by_its_handle_clears_its_cookies() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (phone, csrf) = h.seed_session_from(ivan, Some("phone browser")).await;
    let handle = h.session_handles(&phone).await[0].clone();

    let (status, cookies) = h
        .send_cookies(
            "DELETE",
            &format!("/api/me/sessions/{handle}"),
            &session_headers(&phone, &csrf),
            None,
        )
        .await;
    let (after, _) = h.send("GET", "/api/me", &[cookie(&phone)], None).await;

    let cleared: Vec<bool> = ["cider_session=", "cider_csrf="]
        .iter()
        .map(|name| {
            cookies
                .iter()
                .any(|cookie| cookie.starts_with(name) && cookie.contains("Max-Age=0"))
        })
        .collect();
    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![true, true],
            StatusCode::UNAUTHORIZED
        ),
        (status, cleared, after),
        "signing out this device ends its session and clears both cookies; got {cookies:?}",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn session_sign_outs_require_csrf() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let (laptop, _) = h.seed_session_from(ivan, Some("laptop browser")).await;
    let (phone, _) = h.seed_session_from(ivan, Some("phone browser")).await;
    let laptop_handle = h.session_handles(&phone).await[1].clone();

    let (one, _) = h
        .send(
            "DELETE",
            &format!("/api/me/sessions/{laptop_handle}"),
            &[cookie(&phone)],
            None,
        )
        .await;
    let (others, _) = h
        .send(
            "POST",
            "/api/me/sessions/sign-out-others",
            &[cookie(&phone)],
            None,
        )
        .await;
    let (laptop_after, _) = h.send("GET", "/api/me", &[cookie(&laptop)], None).await;

    assert_eq!(
        (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN, StatusCode::OK),
        (one, others, laptop_after),
        "a sign-out without the session's CSRF token is refused and signs nothing out",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn signing_out_other_sessions_keeps_this_device_and_other_users() {
    let h = harness().await;
    let ivan = h.seed_user("ivan", "correct horse", Role::Admin).await;
    let lily = h.seed_user("lily", "battery staple", Role::User).await;
    let (laptop, _) = h.seed_session_from(ivan, Some("laptop browser")).await;
    let (phone, csrf) = h.seed_session_from(ivan, Some("phone browser")).await;
    let (theirs, _) = h.seed_session_from(lily, Some("her browser")).await;

    let (status, _) = h
        .send(
            "POST",
            "/api/me/sessions/sign-out-others",
            &session_headers(&phone, &csrf),
            None,
        )
        .await;
    let mut after = Vec::new();
    for session in [&phone, &laptop, &theirs] {
        after.push(h.send("GET", "/api/me", &[cookie(session)], None).await.0);
    }

    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![StatusCode::OK, StatusCode::UNAUTHORIZED, StatusCode::OK]
        ),
        (status, after),
        "only the caller's other sessions end",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn each_auth_layer_answers_each_credential() {
    let h = harness().await;
    let c = h.seed_matrix_credentials().await;
    let (admin_session, _csrf) = &c.admin_session;

    let cells = h
        .matrix_cells(&[
            ("none", vec![]),
            ("admin key", vec![bearer(&c.admin_key)]),
            ("user key", vec![bearer(&c.user_key)]),
            ("unmatched key", vec![bearer(&c.unmatched_key)]),
            ("orphan key", vec![bearer(&c.orphan_key)]),
            ("admin session", vec![cookie(admin_session)]),
            ("user session", vec![cookie(&c.user_session)]),
            ("expired session", vec![cookie(&c.expired_session)]),
            ("orphan session", vec![cookie(&c.orphan_session)]),
            (
                "user key + admin session",
                vec![bearer(&c.user_key), cookie(admin_session)],
            ),
            (
                "unmatched key + admin session",
                vec![bearer(&c.unmatched_key), cookie(admin_session)],
            ),
        ])
        .await;

    let expected = [
        ["none", "401", "401", "401", "401"],
        ["admin key", "401", "401", "200", "200"],
        ["user key", "401", "401", "200", "403"],
        ["unmatched key", "401", "401", "401", "401"],
        ["orphan key", "401", "401", "401", "401"],
        ["admin session", "200", "200", "200", "200"],
        ["user session", "200", "403", "200", "403"],
        ["expired session", "401", "401", "401", "401"],
        ["orphan session", "401", "401", "401", "401"],
        ["user key + admin session", "200", "200", "200", "403"],
        ["unmatched key + admin session", "200", "200", "200", "200"],
    ]
    .iter()
    .flat_map(|[name, statuses @ ..]| {
        MATRIX_LAYERS
            .iter()
            .zip(statuses)
            .map(move |(layer, status)| format!("{name} x {}: {status}", layer.name))
    })
    .collect::<Vec<_>>();
    assert_eq!(
        expected, cells,
        "each credential answers each layer's GET route with the expected status",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn an_unsafe_request_with_a_wrong_csrf_token_is_refused_by_each_csrf_layer() {
    let h = harness().await;
    let c = h.seed_matrix_credentials().await;
    let (admin_session, csrf) = &c.admin_session;

    let mut cells = Vec::new();
    for layer in &MATRIX_LAYERS {
        let Some((method, uri)) = layer.csrf_guarded else {
            continue;
        };
        let (status, _body) = h
            .send(
                method,
                uri,
                &[
                    cookie(admin_session),
                    ("x-csrf-token", format!("{csrf}-wrong")),
                ],
                Some(json!({"username": "eve", "password": "pw", "role": "user"})),
            )
            .await;
        cells.push(format!("{}: {}", layer.name, status.as_u16()));
    }

    assert_eq!(
        vec![
            "require_session: 403",
            "require_session+require_admin: 403",
            "require_admin_either: 403",
        ],
        cells,
        "each CSRF-guarding layer refuses an admin session's unsafe request carrying a wrong \
         token",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_key_lookup_error_never_falls_through_to_the_session() {
    let h = harness().await;
    let c = h.seed_matrix_credentials().await;
    let (admin_session, _csrf) = &c.admin_session;
    cider_test_support::fault::drop_table(&h.storage, "api_keys").await;

    let headers = [bearer(&c.admin_key), cookie(admin_session)];
    let mut statuses = Vec::new();
    for uri in ["/api/me", "/api/activity"] {
        statuses.push(h.send("GET", uri, &headers, None).await.0);
    }

    assert_eq!(
        vec![
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::INTERNAL_SERVER_ERROR
        ],
        statuses,
        "require_either and require_admin_either answer the key lookup's error, never the \
         session behind it",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_login_without_a_password_answers_the_error_envelope() {
    let h = harness().await;

    let (status, body) = h
        .send("POST", "/api/login", &[], Some(json!({"username": "op"})))
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid request body"}),
        ),
        (status, body),
        "a malformed login body answers 400 in the error envelope",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_user_create_with_a_non_json_body_answers_the_error_envelope() {
    let h = harness().await;
    let admin = h.seed_user("admin", "pw", Role::Admin).await;
    let (sid, csrf) = h.seed_session(admin).await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/users")
        .extension(ConnectInfo(h.peer))
        .header("cookie", format!("cider_session={sid}"))
        .header("x-csrf-token", csrf)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("username=eve&password=pw&role=user"))
        .expect("request");

    let response = h.router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid request body"}),
        ),
        (status, body),
        "a non-JSON body answers 400 in the error envelope",
    );
    h.storage.close().await;
}

impl Harness {
    async fn seed_matrix_credentials(&self) -> MatrixCredentials {
        let admin = self.seed_user("admin", "pw", Role::Admin).await;
        let user = self.seed_user("bob", "pw", Role::User).await;
        let orphan = self.seed_user("gone", "pw", Role::Admin).await;
        let expired = SqliteSessionStore::new(self.storage.pool().clone())
            .create_session(admin, 60, now() - 3_600, None, None)
            .await
            .expect("expired session")
            .id;
        let credentials = MatrixCredentials {
            admin_key: self.seed_key(admin).await,
            user_key: self.seed_key_ignoring_role(user).await,
            unmatched_key: GeneratedApiKey::mint(RouterDeps::TEST_SIGNING_KEY)
                .plaintext
                .to_string(),
            orphan_key: self.seed_key(orphan).await,
            admin_session: self.seed_session(admin).await,
            user_session: self.seed_session(user).await.0,
            expired_session: expired,
            orphan_session: self.seed_session(orphan).await.0,
        };
        cider_test_support::fault::delete_ignoring_foreign_keys(&self.storage, "users", orphan)
            .await;
        credentials
    }

    async fn matrix_cells(
        &self,
        credentials: &[(&str, Vec<(&'static str, String)>)],
    ) -> Vec<String> {
        let mut cells = Vec::new();
        for (name, headers) in credentials {
            for layer in &MATRIX_LAYERS {
                let (status, _body) = self.send("GET", layer.read, headers, None).await;
                cells.push(format!("{name} x {}: {}", layer.name, status.as_u16()));
            }
        }
        cells
    }
}
