//! Top-level router assembly.
//!
//! Builds the Axum router used by `apps/ciderd`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::handler::Handler as _;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router, middleware};
use cider_common::auth::ratelimit::{LoginRateLimitConfig, LoginRateLimiter};
use cider_common::error::CiderError;
use cider_common::health::health_handler;
use cider_common::middleware::logging;
use cider_common::settings_validation::EgressPolicy;
#[cfg(feature = "test-util")]
use cider_events::BusConfig;
use cider_events::EventBus;
use cider_import::AdoptionLock;
use cider_search::AdapterCache;
use cider_storage::Storage;
use tower_http::limit::RequestBodyLimitLayer;

use crate::activity_routes;
use crate::artwork::ArtworkCache;
use crate::auth_routes::{
    self, bootstrap, bootstrap_status, change_my_password, login, logout, require_admin,
    require_admin_either, require_csrf, require_either, require_session,
};
use crate::blocklist_routes;
use crate::calendar_routes::{self, calendar_ics};
use crate::config_routes;
use crate::config_routes::cleanup::CleanupPort;
use crate::config_routes::library_scan::decision::ReviewDecisionLock;
use crate::config_routes::library_scan::port::ScanReviewExecutor;
use crate::credential_probe::CredentialProbe;
use crate::folder::FolderJudge;
use crate::fs_routes;
use crate::hardlinks::Hardlinks;
use crate::home_routes;
use crate::library_search_routes;
use crate::me_routes::me;
use crate::movie_routes::{self, MovieLibrary};
use crate::music_routes::{self, ArtistLibrary};
use crate::operator_routes::OperatorRoutes;
use crate::request_routes::{self, BrowseProvider, RequestOps};
use crate::restart::RestartTrigger;
use crate::scan_live::ScanLive;
use crate::search_routes;
use crate::series_routes::{self, SeriesLibrary};
use crate::state::{ApiKeyVerifier, ApiState, SecurityStatus};
use crate::subtitles_live::SubtitlesLive;
use crate::trust::TrustConfig;
use crate::user_routes::{
    create_user, create_user_key, delete_user, list_user_keys, list_users, revoke_user_key,
    update_user,
};

use crate::openapi::OPENAPI_JSON;
use crate::ready::ready_handler;
use crate::spa::{self, spa_handler};
use crate::title_writes;
use crate::version::version_handler;
use crate::ws::EventHub;
use crate::ws::socket::ws_handler;
#[cfg(feature = "test-util")]
use crate::{
    config_routes::cleanup::NullCleanup, config_routes::library_scan::port::NullScanReviewExecutor,
    credential_probe::NoopProbe, movie_routes::test_fake::FakeMovieLibrary,
};

// JSON-only API surface; 1 MiB is well above anything the operator submits to us today.
const REQUEST_BODY_LIMIT_BYTES: usize = 1024 * 1024;

// The search fan-out's per-indexer deadline must stay below this: the 28s ceiling caps even a raised per-indexer timeout under the 30s layer, or one hanging indexer would turn a whole interactive search into a layer-killed 503 instead of partial results.
const REQUEST_TIMEOUT_SECS: u64 = 30;

const ROUTE_HEALTH: &str = "/health";
const ROUTE_READY: &str = "/ready";
const ROUTE_VERSION: &str = "/api/version";
const ROUTE_OPENAPI_JSON: &str = "/api/openapi.json";
const ROUTE_WS: &str = "/ws";

// Public iCal feed — mounted on the OUTER router (token-authed via `?token=`), not under the api-key layer, since calendar apps cannot send `X-API-Key`.
const ROUTE_CALENDAR_ICS: &str = "/api/calendar.ics";

const ROUTE_LOGIN: &str = "/api/login";
const ROUTE_BOOTSTRAP_STATUS: &str = "/api/bootstrap/status";
const ROUTE_BOOTSTRAP: &str = "/api/bootstrap";
const ROUTE_LOGOUT: &str = "/api/logout";
const ROUTE_ME_PASSWORD: &str = "/api/me/password";
const ROUTE_ME_SESSIONS: &str = "/api/me/sessions";
const ROUTE_ME_SESSIONS_SIGN_OUT_OTHERS: &str = "/api/me/sessions/sign-out-others";
const ROUTE_ME_SESSION_BY_HANDLE: &str = "/api/me/sessions/{handle}";
const ROUTE_USERS: &str = "/api/users";
const ROUTE_USER_BY_ID: &str = "/api/users/{id}";
const ROUTE_USER_KEYS: &str = "/api/users/{id}/keys";
const ROUTE_USER_KEY_BY_ID: &str = "/api/users/{id}/keys/{key_id}";

const ROUTE_ME: &str = "/api/me";
// Reachable by BOTH the operator admin SPA and the public request portal via `require_either` (any authenticated session OR api key); a GET, so CSRF-exempt.
const ROUTE_ARTWORK: &str = "/api/artwork";

/// The collaborators the router's routes use.
pub struct RouterDeps {
    /// Persistence facade the routes read and write through.
    pub storage: Storage,
    /// Api-key signing key: the auth layers and `/ws` verify api keys against
    /// it, and new api keys and calendar feed tokens are signed with it.
    pub verifier: ApiKeyVerifier,
    /// Service name `/health` reports.
    pub service_name: &'static str,
    /// Version `/health` and `/api/version` report.
    pub version: &'static str,
    /// Live-event hub the routes publish to and `/ws` streams from.
    pub events: EventHub,
    /// The hard-link checks the checker records, which the root-folder routes
    /// and Home serve; a route that changes a client or root folder asks for
    /// another round.
    pub hardlinks: Hardlinks,
    /// The live state the scan engine records into, which the scan status and
    /// Home serve.
    pub scan_live: ScanLive,
    /// The live state the making of subtitles records into, which the subtitle
    /// routes and Home serve; a save of its settings wakes it.
    pub subtitles_live: SubtitlesLive,
    /// The judge of the library folders the root-folder routes and Home ask,
    /// shared with the scan engine.
    pub folder_judge: FolderJudge,
    /// Shared cache of indexer and download-client adapters.
    pub adapter_cache: AdapterCache,
    /// Port the `/api/movies` routes other than the file routes drive; `None`
    /// answers those `503`.
    pub movies: Option<Arc<dyn MovieLibrary>>,
    /// Port the cleanup run and account routes drive.
    pub cleanup: Arc<dyn CleanupPort>,
    /// Port the scan-review routes drive.
    pub scan_review_executor: Arc<dyn ScanReviewExecutor>,
    /// The lock the review decisions take turns on, shared with every decision
    /// made outside a request.
    pub scan_review_decisions: ReviewDecisionLock,
    /// Port the `/api/series` routes other than the file routes drive; `None`
    /// answers those `503`, and the calendar and its feed then list no episodes.
    pub series: Option<Arc<dyn SeriesLibrary>>,
    /// Port the `/api/artists` routes, the album lookup, read, delete, refresh,
    /// search-missing and manual-import routes drive; `None` answers those `503`.
    pub artists: Option<Arc<dyn ArtistLibrary>>,
    /// The library's one adoption lock, shared with everything that lands or
    /// moves its files; the delete of a song's file from disk takes its turn.
    pub adoptions: AdoptionLock,
    /// Running webhook delivery bus the `/api/webhooks` routes and
    /// `PUT /api/webhooks-settings` use.
    pub event_bus: Arc<EventBus>,
    /// Live private-target opt-in: the webhook, indexer, download-client, Plex,
    /// Jellyfin and subtitle settings routes check targets against it, and
    /// `PUT /api/webhooks-settings` stores into it.
    pub egress: EgressPolicy,
    /// Trusted proxies and the cookie `Secure` override.
    pub trust: TrustConfig,
    /// Artwork proxy and on-disk cache behind `GET /api/artwork`.
    pub artwork: ArtworkCache,
    /// Port the request create and decision routes drive; `None` answers them `503`.
    pub request_ops: Option<Arc<dyn RequestOps>>,
    /// Port the request-portal browse routes drive; `None` answers them `503`.
    pub browse: Option<Arc<dyn BrowseProvider>>,
    /// Credential probes the metadata, Plex, Jellyfin and subtitle settings
    /// routes run.
    pub probe: Arc<dyn CredentialProbe>,
    /// Secret posture `GET /api/security-status` reports.
    pub security_status: SecurityStatus,
    /// In-place restart a metadata, Plex or Jellyfin settings save asks for.
    pub restart: RestartTrigger,
}

#[cfg(feature = "test-util")]
impl RouterDeps {
    /// Signing key of the test verifier.
    pub const TEST_SIGNING_KEY: &'static [u8] = b"router-test-signing-key";

    /// Dependencies over `storage` with an empty movie library, no-op ports,
    /// every other optional port unwired and a verifier over
    /// [`RouterDeps::TEST_SIGNING_KEY`].
    // allow-reason: a fixture that cannot be set up fails the test that asked for it.
    #[allow(clippy::expect_used)]
    pub fn for_tests(storage: Storage) -> Self {
        let (event_bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("the webhook bus starts");
        Self {
            storage,
            verifier: ApiKeyVerifier::from_test_key(Self::TEST_SIGNING_KEY)
                .expect("the test signing key is long enough"),
            service_name: "cider-test",
            version: "0.0.0",
            events: EventHub::new(),
            hardlinks: Hardlinks::default(),
            scan_live: ScanLive::default(),
            subtitles_live: SubtitlesLive::default(),
            folder_judge: FolderJudge::default(),
            adapter_cache: AdapterCache::default(),
            movies: Some(Arc::new(FakeMovieLibrary::default())),
            cleanup: Arc::new(NullCleanup),
            scan_review_executor: Arc::new(NullScanReviewExecutor),
            scan_review_decisions: ReviewDecisionLock::default(),
            series: None,
            artists: None,
            adoptions: AdoptionLock::default(),
            event_bus: Arc::new(event_bus),
            egress: EgressPolicy::new(false),
            trust: TrustConfig::default(),
            artwork: ArtworkCache::new(std::env::temp_dir()),
            request_ops: None,
            browse: None,
            probe: Arc::new(NoopProbe),
            security_status: SecurityStatus::default(),
            restart: RestartTrigger::new(),
        }
    }
}

/// Build the Axum router for `ciderd`, returning it with the one-time token that
/// authorizes `POST /api/bootstrap` until a credentialed admin exists.
// allow-reason: the linear route-registration body is the composition seam's whole job, not extractable logic.
#[allow(clippy::too_many_lines)]
pub fn build_router(deps: RouterDeps) -> (Router, Arc<String>) {
    let service_name = deps.service_name;
    let version = deps.version;
    // The token only authorises `POST /api/bootstrap`, which also requires that no
    // credentialed admin exists yet, so it is inert once the first one does.
    let bootstrap_token = Arc::new(cider_common::auth::session::random_token());

    let state = ApiState::new(
        deps,
        Arc::new(LoginRateLimiter::new(LoginRateLimitConfig::default())),
        Some(Arc::clone(&bootstrap_token)),
    );

    // Authenticated operator data surface: every operator route runs behind the
    // `require_admin_either` layer — an admin api key OR an admin `cider_session`
    // cookie (mutations then carry the session-bound CSRF token; the api-key tier
    // is never CSRF-gated). Built as a sub-router so the auth layer applies to
    // exactly these paths and not to /health, /ready, /api/version,
    // /api/openapi.json, or the SPA fallback.
    let authed = operator_routes()
        .into_iter()
        .fold(Router::new(), |router, (path, methods)| {
            router.route(path, methods)
        })
        .layer(middleware::from_fn_with_state(
            state.clone(),
            title_writes::tell,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_admin_either,
        ));

    let public = Router::new()
        .route(ROUTE_HEALTH, get(health_handler(service_name, version)))
        .route(ROUTE_READY, get(ready_handler))
        .route(ROUTE_VERSION, get(version_handler(version)))
        .route(ROUTE_OPENAPI_JSON, get(openapi_json_handler))
        .route(ROUTE_WS, get(ws_handler));

    // The public iCal feed is mounted OUTSIDE the api-key layer (calendar apps
    // cannot send `X-API-Key`); it authenticates by the `?token=` calendar token
    // it verifies itself. Registered on the outer router alongside /health.
    let public = public.route(ROUTE_CALENDAR_ICS, get(calendar_ics));

    // The request portal is mounted on the OUTER router with its own
    // session-cookie auth layer (a separate scheme from the api-key layer): the
    // `/api/request/*` surface must NOT demand an api key. Merged before
    // `authed` so the two credential schemes stay non-overlapping.
    let public = public.merge(request_routes::build_request_router(&state));

    // Admin password-login surface. `login` + the bootstrap routes are
    // unauthenticated (the operator has no session yet). `logout`,
    // `/api/me/password` and `/api/me/sessions*` sit behind session auth then a
    // session-bound CSRF guard.
    // The `/api/users` CRUD + per-user key minting sit behind session auth then an
    // admin-role guard.
    let login_public = Router::new()
        .route(ROUTE_LOGIN, post(login))
        .route(ROUTE_BOOTSTRAP_STATUS, get(bootstrap_status))
        .route(ROUTE_BOOTSTRAP, post(bootstrap));

    let session_guarded = Router::new()
        .route(ROUTE_LOGOUT, post(logout))
        .route(ROUTE_ME_PASSWORD, post(change_my_password))
        .route(ROUTE_ME_SESSIONS, get(auth_routes::list_my_sessions))
        .route(
            ROUTE_ME_SESSIONS_SIGN_OUT_OTHERS,
            post(auth_routes::sign_out_my_other_sessions),
        )
        .route(
            ROUTE_ME_SESSION_BY_HANDLE,
            axum::routing::delete(auth_routes::sign_out_my_session),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_csrf))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));

    let users_admin = Router::new()
        .route(ROUTE_USERS, get(list_users).post(create_user))
        .route(ROUTE_USER_BY_ID, patch(update_user).delete(delete_user))
        .route(ROUTE_USER_KEYS, get(list_user_keys).post(create_user_key))
        .route(ROUTE_USER_KEY_BY_ID, axum::routing::delete(revoke_user_key))
        .layer(middleware::from_fn_with_state(state.clone(), require_csrf))
        .layer(middleware::from_fn_with_state(state.clone(), require_admin))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));

    // `/api/me` accepts EITHER a valid session cookie OR a valid api
    // key, so both the browser (post-login) and automation reach the identity
    // endpoint. It sits on its own `require_either` layer, distinct from the
    // `authed` surface, which takes an administrator's key or session alone.
    let me_either = Router::new()
        .route(ROUTE_ME, get(me))
        // The artwork proxy shares the `require_either` tier: reachable by the
        // operator admin SPA (api key or admin session) AND the public request
        // portal (a `role=user` session). A GET, so no CSRF layer.
        .route(ROUTE_ARTWORK, get(crate::artwork::get_artwork))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_either,
        ));

    let public = public
        .merge(login_public)
        .merge(session_guarded)
        .merge(users_admin)
        .merge(me_either);

    // Compression stays on the web files alone: an API answer can hold a secret
    // beside text the caller sent, and its compressed size would give it away.
    let router = public
        .merge(authed)
        .fallback(spa_handler.layer(spa::compression()))
        .method_not_allowed_fallback(|| async { CiderError::MethodNotAllowed })
        .with_state(state)
        .layer(RequestBodyLimitLayer::new(REQUEST_BODY_LIMIT_BYTES));
    let router = time_limited(router, Duration::from_secs(REQUEST_TIMEOUT_SECS)).layer(logging());
    (router, bootstrap_token)
}

fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .merge(config_routes::operator_routes())
        .merge(search_routes::operator_routes())
        .merge(movie_routes::operator_routes())
        .merge(fs_routes::operator_routes())
        .merge(activity_routes::operator_routes())
        .merge(blocklist_routes::operator_routes())
        .merge(home_routes::operator_routes())
        .merge(library_search_routes::operator_routes())
        .merge(series_routes::operator_routes())
        .merge(calendar_routes::operator_routes())
        .merge(music_routes::operator_routes())
        .merge(request_routes::admin::operator_routes())
}

fn time_limited(router: Router, limit: Duration) -> Router {
    router.layer(middleware::from_fn_with_state(limit, answer_within))
}

async fn answer_within(
    State(limit): State<Duration>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    tokio::time::timeout(limit, next.run(request))
        .await
        .unwrap_or_else(|_elapsed| CiderError::TimedOut.into_response())
}

// allow-reason: axum handlers must be async even when the body is sync.
#[allow(clippy::unused_async)]
async fn openapi_json_handler() -> Result<Json<serde_json::Value>, StatusCode> {
    let value: &serde_json::Value = &OPENAPI_JSON;
    if value.is_null() {
        Err(StatusCode::INTERNAL_SERVER_ERROR)
    } else {
        Ok(Json(value.clone()))
    }
}

#[cfg(test)]
pub(crate) mod test_harness;
#[cfg(test)]
mod tier_test;

#[cfg(test)]
mod test {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::test_harness::{auth, authed_router, operator_requests, router};

    // Reciprocal pin of the fan-out/router timeout invariant, so lowering `REQUEST_TIMEOUT_SECS` under the fan-out ceiling fails a test in this crate instead of silently turning slow-indexer searches into layer-killed 503s.
    #[test]
    fn request_timeout_stays_above_the_fanout_deadline_ceiling() {
        assert!(
            std::time::Duration::from_secs(super::REQUEST_TIMEOUT_SECS)
                > std::time::Duration::from_secs(28)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_past_the_time_limit_answers_the_timeout_envelope() {
        let router = super::time_limited(
            axum::Router::new().route(
                "/slow",
                axum::routing::get(std::future::pending::<&'static str>),
            ),
            std::time::Duration::from_secs(super::REQUEST_TIMEOUT_SECS),
        );

        let response = router
            .oneshot(
                axum::http::Request::get("/slow")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("the router answers");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");

        assert_eq!(
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                Some(serde_json::json!({
                    "code": "timeout",
                    "message": "the request took too long and was cut off; what it started may \
                                still finish, so reload to see its result",
                })),
            ),
            (status, serde_json::from_slice(&body).ok()),
            "a request past the time limit answers 503 with the JSON error envelope",
        );
    }

    #[tokio::test]
    async fn health_returns_200_and_service_name() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&body).expect("utf-8");
        assert!(text.contains("\"service\":\"cider-test\""));
        pool.close().await;
    }

    #[tokio::test]
    async fn ready_returns_200_when_db_pings() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        pool.close().await;
    }

    #[tokio::test]
    async fn api_version_returns_supplied_version() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/version")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&body).expect("utf-8");
        assert!(text.contains("\"version\":\"0.0.0\""));
        pool.close().await;
    }

    #[tokio::test]
    async fn openapi_json_responds_with_title() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = std::str::from_utf8(&body).expect("utf-8");
        assert!(text.contains("\"cider\""));
        pool.close().await;
    }

    #[cfg(not(feature = "web-embedded"))]
    #[tokio::test]
    async fn unknown_path_falls_through_to_spa_handler_404_without_embed() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/some/spa/route")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::NOT_FOUND, resp.status());
        pool.close().await;
    }

    #[cfg(feature = "web-embedded")]
    #[tokio::test]
    async fn unknown_path_falls_through_to_spa_handler_200_with_embed() {
        let (app, pool, _dir) = router().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/some/spa/route")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::OK, resp.status());
        pool.close().await;
    }

    #[tokio::test]
    async fn the_retired_mcp_routes_answer_not_found() {
        let (app, key, storage, _dir) = authed_router().await;
        let (name, value) = auth(&key);
        for (method, uri) in [
            ("GET", "/api/mcp-tokens"),
            ("POST", "/api/mcp-tokens"),
            ("GET", "/api/mcp-settings"),
        ] {
            let status = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(name.clone(), value.clone())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("response")
                .status();
            assert_eq!(
                StatusCode::NOT_FOUND,
                status,
                "{method} {uri} is no route any more"
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn wrong_key_is_401() {
        let (app, _key, storage, _dir) = authed_router().await;
        let (name, value) = auth("ck_definitely-not-valid-key-aaaaaaaaaaaaaaa");
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/indexers")
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("response");
        assert_eq!(StatusCode::UNAUTHORIZED, resp.status());
        storage.close().await;
    }

    #[tokio::test]
    async fn every_config_route_requires_a_key() {
        let (app, _key, storage, _dir) = authed_router().await;
        for (method, uri) in operator_requests(&storage).await {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(&method)
                        .uri(&uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .expect("response");
            assert_eq!(
                StatusCode::UNAUTHORIZED,
                resp.status(),
                "{method} {uri} is not gated by the api-key layer"
            );
        }
        storage.close().await;
    }
}
