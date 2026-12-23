//! Top-level router assembly.
//!
//! Builds the Axum router used by `apps/ciderd`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{MethodRouter, get, patch, post};
use axum::{Json, Router, middleware};
use cider_common::auth::ratelimit::{LoginRateLimitConfig, LoginRateLimiter};
use cider_common::error::CiderError;
use cider_common::health::health_handler;
use cider_common::middleware::logging;
use cider_common::settings_validation::EgressPolicy;
#[cfg(feature = "test-util")]
use cider_events::BusConfig;
use cider_events::EventBus;
use cider_search::AdapterCache;
use cider_storage::Storage;
use tower_http::limit::RequestBodyLimitLayer;

use crate::acquisition_routes::album::album_acquisition;
use crate::acquisition_routes::episode::episode_acquisition;
use crate::acquisition_routes::movie::movie_acquisition;
use crate::activity_routes::{self, list_activity};
use crate::artwork::ArtworkCache;
use crate::auth_routes::{
    self, bootstrap, bootstrap_status, change_my_password, login, logout, require_admin,
    require_admin_either, require_csrf, require_either, require_session,
};
use crate::blocklist_routes::{delete_blocklist_entry, list_blocklist};
use crate::calendar_routes::ical::calendar_ics;
use crate::calendar_routes::tokens::{
    create_calendar_token, list_calendar_tokens, revoke_calendar_token,
};
use crate::config_routes::browse_settings::{get_browse_settings, update_browse_settings};
use crate::config_routes::cleanup::CleanupPort;
use crate::config_routes::cleanup::{
    get_cleanup_run, get_cleanup_settings, list_cleanup_accounts, list_cleanup_runs, run_cleanup,
    update_cleanup_settings,
};
use crate::config_routes::download_clients::{
    create_download_client, delete_download_client, list_download_clients, test_download_client,
    test_unsaved_download_client, update_download_client,
};
use crate::config_routes::download_settings::{
    apply_cutoff, get_download_settings, update_download_settings,
};
use crate::config_routes::indexer_settings::{get_indexer_settings, update_indexer_settings};
use crate::config_routes::indexers::{
    create_indexer, delete_indexer, list_indexers, test_indexer, test_unsaved_indexer,
    update_indexer,
};
use crate::config_routes::jellyfin_settings;
use crate::config_routes::library_scan::{
    ReviewDecisionLock, ScanReviewExecutor, apply_scan_review, get_scan_review_item,
    list_scan_review, list_scan_review_files, scan_status, search_scan_review, start_scan,
};
use crate::config_routes::metadata_settings::{
    get_metadata_settings, test_metadata_settings, update_metadata_settings,
};
use crate::config_routes::plex_settings::{
    get_plex_settings, list_plex_sections, test_plex_settings, update_plex_settings,
};
use crate::config_routes::quality_profiles::{
    create_quality_profile, delete_quality_profile, get_quality_profile, list_quality_profiles,
    update_quality_profile,
};
use crate::config_routes::reconcile_settings::{get_reconcile_settings, update_reconcile_settings};
use crate::config_routes::root_folders::{
    accept_copies, create_root_folder, delete_root_folder, get_root_folder, list_root_folders,
};
use crate::config_routes::security_status::get_security_status;
use crate::config_routes::setup_status::{complete_setup, get_setup_status};
use crate::config_routes::webhooks::{
    create_webhook, delete_webhook, get_webhook, list_webhooks, recent_webhook, test_webhook,
    update_webhook,
};
use crate::config_routes::webhooks_settings::{get_webhooks_settings, update_webhooks_settings};
use crate::credential_probe::CredentialProbe;
use crate::fs_routes::browse;
use crate::home_routes;
use crate::library_search_routes;
use crate::me_routes::me;
use crate::movie_routes::MovieLibrary;
use crate::movie_routes::files::{delete_movie_file, list_movie_files};
use crate::movie_routes::handlers::{
    add_movie, delete_movie, get_movie, grab_release, list_movies, lookup_movie_by_imdb,
    lookup_movie_detail, lookup_movies, movie_history, refresh_movie, search_movie,
    search_movie_missing, update_movie,
};
use crate::music_routes::ArtistLibrary;
use crate::music_routes::files::{delete_album_file, list_album_files};
use crate::music_routes::handlers::{
    self as music_handlers, add_artist, add_to_artist, artist_history, create_metadata_profile,
    delete_album, delete_artist, delete_metadata_profile, get_album, get_artist, grab_album,
    list_albums, list_artists, list_metadata_profiles, lookup_albums, lookup_artists,
    refresh_album, search_album, search_album_missing, search_artist, search_artist_missing,
    set_album_monitored, set_track_monitored, update_artist, update_metadata_profile,
};
use crate::music_routes::manual_import::{
    list_manual_import_downloads, list_manual_import_files, manual_import,
};
use crate::request_routes::{BrowseProvider, RequestOps};
use crate::restart::RestartTrigger;
use crate::search_routes::{
    get_queue_item, grab, list_queue, pause_queue_item, remove_queue_item, resume_queue_item,
    search,
};
use crate::series_routes::SeriesLibrary;
use crate::series_routes::files::{delete_episode_file, list_episode_files, series_owned_files};
use crate::series_routes::handlers::{
    add_series, calendar, delete_series, get_series, grab_episode, grab_season, grab_series,
    list_episodes, list_series, lookup_series, refresh_series, search_episode, search_season,
    search_series, search_series_missing, series_history, set_episode_monitored,
    set_season_monitored, set_series_aliases, update_series,
};
use crate::state::{ApiKeyVerifier, ApiState, SecurityStatus};
use crate::trust::TrustConfig;
use crate::user_routes::{
    create_user, create_user_key, delete_user, list_user_keys, list_users, revoke_user_key,
    update_user,
};

use crate::openapi::OPENAPI_JSON;
use crate::plex_links::{self, PlexLinks};
use crate::ready::ready_handler;
use crate::spa::spa_handler;
use crate::title_writes;
use crate::version::version_handler;
use crate::ws::{EventHub, ws_handler};
#[cfg(feature = "test-util")]
use crate::{
    config_routes::cleanup::NullCleanup, config_routes::library_scan::NullScanReviewExecutor,
    credential_probe::NoopProbe, movie_routes::test_fake::FakeMovieLibrary, plex_links::NoPlex,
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

const ROUTE_CLEANUP: &str = "/api/cleanup";
const ROUTE_CLEANUP_RUNS: &str = "/api/cleanup/runs";
const ROUTE_CLEANUP_RUN: &str = "/api/cleanup/run";
const ROUTE_CLEANUP_ACCOUNTS: &str = "/api/cleanup/accounts";

const ROUTE_LIBRARY_SCAN: &str = "/api/library/scan";
const ROUTE_LIBRARY_SCAN_REVIEW: &str = "/api/library/scan/review";
const ROUTE_LIBRARY_SCAN_REVIEW_ITEM: &str = "/api/library/scan/review/{id}";
const ROUTE_LIBRARY_SCAN_REVIEW_FILES: &str = "/api/library/scan/review/{id}/files";
const ROUTE_LIBRARY_SCAN_REVIEW_SEARCH: &str = "/api/library/scan/review/{id}/search";
const ROUTE_DOWNLOAD_SETTINGS: &str = "/api/download-settings";
const ROUTE_APPLY_CUTOFF: &str = "/api/download-settings/apply-cutoff";
const ROUTE_SETUP_STATUS: &str = "/api/setup/status";
const ROUTE_METADATA_SETTINGS: &str = "/api/metadata-settings";
const ROUTE_METADATA_SETTINGS_TEST: &str = "/api/metadata-settings/test";
const ROUTE_PLEX_SETTINGS: &str = "/api/plex-settings";
const ROUTE_PLEX_SETTINGS_TEST: &str = "/api/plex-settings/test";
const ROUTE_PLEX_SETTINGS_SECTIONS: &str = "/api/plex-settings/sections";
const ROUTE_JELLYFIN_SETTINGS: &str = "/api/jellyfin-settings";
const ROUTE_JELLYFIN_SETTINGS_TEST: &str = "/api/jellyfin-settings/test";
const ROUTE_WEBHOOKS_SETTINGS: &str = "/api/webhooks-settings";
const ROUTE_RECONCILE_SETTINGS: &str = "/api/reconcile-settings";
const ROUTE_INDEXER_SETTINGS: &str = "/api/indexer-settings";
const ROUTE_BROWSE_SETTINGS: &str = "/api/browse-settings";
const ROUTE_SECURITY_STATUS: &str = "/api/security-status";

const ROUTE_INDEXERS: &str = "/api/indexers";
const ROUTE_INDEXER_BY_ID: &str = "/api/indexers/{id}";
const ROUTE_INDEXER_TEST: &str = "/api/indexers/{id}/test";
// The literal `test` segment takes precedence over the `/api/indexers/{id}` dynamic route, so it never reads as an id.
const ROUTE_INDEXER_TEST_UNSAVED: &str = "/api/indexers/test";
const ROUTE_DOWNLOAD_CLIENTS: &str = "/api/download-clients";
const ROUTE_DOWNLOAD_CLIENT_BY_ID: &str = "/api/download-clients/{id}";
const ROUTE_DOWNLOAD_CLIENT_TEST: &str = "/api/download-clients/{id}/test";
const ROUTE_DOWNLOAD_CLIENT_TEST_UNSAVED: &str = "/api/download-clients/test";

const ROUTE_SEARCH: &str = "/api/search";
const ROUTE_GRAB: &str = "/api/grab";
const ROUTE_QUEUE: &str = "/api/queue";
const ROUTE_QUEUE_BY_ID: &str = "/api/queue/{id}";
const ROUTE_QUEUE_PAUSE: &str = "/api/queue/{id}/pause";
const ROUTE_QUEUE_RESUME: &str = "/api/queue/{id}/resume";

const ROUTE_MOVIES: &str = "/api/movies";
const ROUTE_MOVIE_LOOKUP: &str = "/api/movies/lookup";
const ROUTE_MOVIE_LOOKUP_TMDB: &str = "/api/movies/lookup/{tmdb_id}";
const ROUTE_MOVIE_LOOKUP_IMDB: &str = "/api/movies/lookup/imdb/{imdb_id}";
const ROUTE_MOVIE_BY_ID: &str = "/api/movies/{id}";
const ROUTE_MOVIE_HISTORY: &str = "/api/movies/{id}/history";
const ROUTE_MOVIE_ACQUISITION: &str = "/api/movies/{id}/acquisition";
const ROUTE_MOVIE_REFRESH: &str = "/api/movies/{id}/refresh";
const ROUTE_MOVIE_SEARCH: &str = "/api/movies/{id}/search";
const ROUTE_MOVIE_SEARCH_MISSING: &str = "/api/movies/{id}/search-missing";
const ROUTE_MOVIE_GRAB: &str = "/api/movies/{id}/grab";
const ROUTE_MOVIE_FILES: &str = "/api/movies/{id}/files";
const ROUTE_MOVIE_FILE_BY_ID: &str = "/api/movies/{id}/files/{file_id}";
const ROUTE_MOVIE_PLEX_LINK: &str = "/api/movies/{id}/plex-link";

const ROUTE_SERIES: &str = "/api/series";
const ROUTE_SERIES_LOOKUP: &str = "/api/series/lookup";
const ROUTE_SERIES_BY_ID: &str = "/api/series/{id}";
const ROUTE_SERIES_SEASON: &str = "/api/series/{id}/seasons/{number}";
const ROUTE_SERIES_EPISODES: &str = "/api/series/{id}/episodes";
const ROUTE_SERIES_EPISODE: &str = "/api/series/{id}/episodes/{episode_id}";
const ROUTE_SERIES_EPISODE_FILES: &str = "/api/series/{id}/episodes/{episode_id}/files";
const ROUTE_SERIES_OWNED_FILES: &str = "/api/series/{id}/owned-files";
const ROUTE_EPISODE_ACQUISITION: &str = "/api/episodes/{id}/acquisition";
const ROUTE_SERIES_EPISODE_FILE_BY_ID: &str =
    "/api/series/{id}/episodes/{episode_id}/files/{file_id}";
const ROUTE_SERIES_SEARCH: &str = "/api/series/{id}/search";
const ROUTE_SERIES_SEARCH_MISSING: &str = "/api/series/{id}/search-missing";
const ROUTE_SERIES_SEASON_SEARCH: &str = "/api/series/{id}/seasons/{number}/search";
const ROUTE_SERIES_EPISODE_SEARCH: &str = "/api/series/{id}/episodes/{episode_id}/search";
const ROUTE_SERIES_GRAB: &str = "/api/series/{id}/grab";
const ROUTE_SERIES_SEASON_GRAB: &str = "/api/series/{id}/seasons/{number}/grab";
const ROUTE_SERIES_EPISODE_GRAB: &str = "/api/series/{id}/episodes/{episode_id}/grab";
const ROUTE_SERIES_HISTORY: &str = "/api/series/{id}/history";
const ROUTE_SERIES_REFRESH: &str = "/api/series/{id}/refresh";
const ROUTE_SERIES_ALIASES: &str = "/api/series/{id}/aliases";
const ROUTE_SERIES_PLEX_LINK: &str = "/api/series/{id}/plex-link";
const ROUTE_CALENDAR: &str = "/api/calendar";
// Public iCal feed — mounted on the OUTER router (token-authed via `?token=`), not under the api-key layer, since calendar apps cannot send `X-API-Key`.
const ROUTE_CALENDAR_ICS: &str = "/api/calendar.ics";
const ROUTE_CALENDAR_TOKENS: &str = "/api/calendar/tokens";
const ROUTE_CALENDAR_TOKEN_BY_ID: &str = "/api/calendar/tokens/{id}";

const ROUTE_ARTISTS: &str = "/api/artists";
// Registered BEFORE `/api/artists/{id}` so the literal `lookup` segment wins the match (else the dynamic id route shadows it).
const ROUTE_ARTIST_LOOKUP: &str = "/api/artists/lookup";
const ROUTE_ARTIST_BY_ID: &str = "/api/artists/{id}";
const ROUTE_ARTIST_HISTORY: &str = "/api/artists/{id}/history";
const ROUTE_ARTIST_SEARCH: &str = "/api/artists/{id}/search";
const ROUTE_ARTIST_SEARCH_MISSING: &str = "/api/artists/{id}/search-missing";
const ROUTE_ARTIST_ALBUMS: &str = "/api/artists/{id}/albums";
const ROUTE_ARTIST_STUDIO_ALBUMS: &str = "/api/artists/{id}/studio-albums";
const ROUTE_ARTIST_ALBUM: &str = "/api/artists/{id}/albums/{album_id}";
const ROUTE_ARTIST_ALBUM_TRACK: &str = "/api/artists/{id}/albums/{album_id}/tracks/{track_id}";
const ROUTE_ARTIST_ALBUM_SEARCH: &str = "/api/artists/{id}/albums/{album_id}/search";
const ROUTE_ARTIST_ALBUM_GRAB: &str = "/api/artists/{id}/albums/{album_id}/grab";
const ROUTE_ARTIST_PLEX_LINK: &str = "/api/artists/{id}/plex-link";
const ROUTE_ALBUMS: &str = "/api/albums";
const ROUTE_ALBUM_LOOKUP: &str = "/api/albums/lookup";
const ROUTE_ALBUMS_SEARCH_MISSING: &str = "/api/albums/search-missing";
const ROUTE_ALBUM_BY_ID: &str = "/api/albums/{id}";
const ROUTE_ALBUM_REFRESH: &str = "/api/albums/{id}/refresh";
const ROUTE_ALBUM_ACQUISITION: &str = "/api/albums/{id}/acquisition";
const ROUTE_ALBUM_SEARCH_MISSING: &str = "/api/albums/{id}/search-missing";
const ROUTE_ALBUM_MANUAL_IMPORT: &str = "/api/albums/{id}/manual-import";
const ROUTE_ALBUM_MANUAL_IMPORT_DOWNLOAD: &str = "/api/albums/{id}/manual-import/{grab_id}";
const ROUTE_ALBUM_FILES: &str = "/api/albums/{album_id}/files";
const ROUTE_ALBUM_FILE_BY_ID: &str = "/api/albums/{album_id}/files/{file_id}";
const ROUTE_ALBUM_PLEX_LINK: &str = "/api/albums/{id}/plex-link";
const ROUTE_METADATA_PROFILES: &str = "/api/metadata-profiles";
const ROUTE_METADATA_PROFILE_BY_ID: &str = "/api/metadata-profiles/{id}";

const ROUTE_ME: &str = "/api/me";
// Reachable by BOTH the operator admin SPA and the public request portal via `require_either` (any authenticated session OR api key); a GET, so CSRF-exempt.
const ROUTE_ARTWORK: &str = "/api/artwork";

const ROUTE_HOME: &str = "/api/home";
const ROUTE_DOWNLOADS: &str = "/api/downloads";
const ROUTE_LIBRARY_SEARCH: &str = "/api/library/search";

const ROUTE_FS_BROWSE: &str = "/api/fs/browse";

const ROUTE_ROOT_FOLDERS: &str = "/api/root-folders";
const ROUTE_ROOT_FOLDER_BY_ID: &str = "/api/root-folders/{id}";
const ROUTE_ROOT_FOLDER_ACCEPT_COPIES: &str = "/api/root-folders/{id}/accept-copies";

const ROUTE_QUALITY_PROFILES: &str = "/api/quality-profiles";
const ROUTE_QUALITY_PROFILE_BY_ID: &str = "/api/quality-profiles/{id}";

const ROUTE_WEBHOOKS: &str = "/api/webhooks";
const ROUTE_WEBHOOK_BY_ID: &str = "/api/webhooks/{id}";
const ROUTE_WEBHOOK_TEST: &str = "/api/webhooks/{id}/test";
const ROUTE_WEBHOOK_RECENT: &str = "/api/webhooks/{id}/recent";

const ROUTE_ACTIVITY: &str = "/api/activity";
const ROUTE_ACTIVITY_DAYS: &str = "/api/activity/days";
const ROUTE_BLOCKLIST: &str = "/api/blocklist";
const ROUTE_BLOCKLIST_BY_RELEASE: &str = "/api/blocklist/{release_id}";

const ROUTE_ADMIN_REQUESTS: &str = "/api/admin/requests";
const ROUTE_ADMIN_REQUEST_APPROVE: &str = "/api/admin/requests/{id}/approve";
const ROUTE_ADMIN_REQUEST_DECLINE: &str = "/api/admin/requests/{id}/decline";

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
    /// Running webhook delivery bus the `/api/webhooks` routes and
    /// `PUT /api/webhooks-settings` use.
    pub event_bus: Arc<EventBus>,
    /// Live private-target opt-in: the webhook, indexer, download-client, Plex
    /// and Jellyfin routes check targets against it, and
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
    /// Credential probes the metadata, Plex and Jellyfin settings routes run.
    pub probe: Arc<dyn CredentialProbe>,
    /// Port the `…/plex-link` routes find a title in Plex through.
    pub plex_links: Arc<dyn PlexLinks>,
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
            adapter_cache: AdapterCache::default(),
            movies: Some(Arc::new(FakeMovieLibrary::default())),
            cleanup: Arc::new(NullCleanup),
            scan_review_executor: Arc::new(NullScanReviewExecutor),
            scan_review_decisions: ReviewDecisionLock::default(),
            series: None,
            artists: None,
            event_bus: Arc::new(event_bus),
            egress: EgressPolicy::new(false),
            trust: TrustConfig::default(),
            artwork: ArtworkCache::new(std::env::temp_dir()),
            request_ops: None,
            browse: None,
            probe: Arc::new(NoopProbe),
            plex_links: Arc::new(NoPlex),
            security_status: SecurityStatus::default(),
            restart: RestartTrigger::new(),
        }
    }
}

// The operator routes as data rather than a `Router`, so the gating tests can
// walk every path and method registered behind the operator's auth layer.
#[derive(Default)]
struct OperatorRoutes(Vec<(&'static str, MethodRouter<ApiState>)>);

impl OperatorRoutes {
    fn route(mut self, path: &'static str, methods: MethodRouter<ApiState>) -> Self {
        self.0.push((path, methods));
        self
    }

    fn into_router(self) -> Router<ApiState> {
        self.0
            .into_iter()
            .fold(Router::new(), |router, (path, methods)| {
                router.route(path, methods)
            })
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
        .into_router()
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
    let public = public.merge(crate::request_routes::build_request_router(&state));

    // Admin password-login surface. `login` + the bootstrap routes are
    // unauthenticated (the operator has no session yet). `logout`,
    // `/api/me/password` and `/api/me/sessions*` sit behind session auth then a
    // session-bound CSRF guard.
    // The `/api/users` CRUD + per-user key minting sit behind session auth then an
    // admin-role guard.
    let login_public = Router::new()
        .route("/api/login", post(login))
        .route("/api/bootstrap/status", get(bootstrap_status))
        .route("/api/bootstrap", post(bootstrap));

    let session_guarded = Router::new()
        .route("/api/logout", post(logout))
        .route("/api/me/password", post(change_my_password))
        .route("/api/me/sessions", get(auth_routes::list_my_sessions))
        .route(
            "/api/me/sessions/sign-out-others",
            post(auth_routes::sign_out_my_other_sessions),
        )
        .route(
            "/api/me/sessions/{handle}",
            axum::routing::delete(auth_routes::sign_out_my_session),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_csrf))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));

    let users_admin = Router::new()
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/users/{id}", patch(update_user).delete(delete_user))
        .route(
            "/api/users/{id}/keys",
            get(list_user_keys).post(create_user_key),
        )
        .route(
            "/api/users/{id}/keys/{key_id}",
            axum::routing::delete(revoke_user_key),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_csrf))
        .layer(middleware::from_fn_with_state(state.clone(), require_admin))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));

    // `/api/me` accepts EITHER a valid session cookie OR a valid api
    // key, so both the browser (post-login) and automation reach the identity
    // endpoint. It sits on its own `require_either` layer, distinct from the
    // api-key-only `authed` surface (where a non-admin key is now rejected).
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

    let router = public
        .merge(authed)
        .fallback(spa_handler)
        .method_not_allowed_fallback(|| async { CiderError::MethodNotAllowed })
        .with_state(state)
        .layer(RequestBodyLimitLayer::new(REQUEST_BODY_LIMIT_BYTES));
    let router = time_limited(router, Duration::from_secs(REQUEST_TIMEOUT_SECS)).layer(logging());
    (router, bootstrap_token)
}

// allow-reason: one registration per operator route; the list is the function's whole job.
#[allow(clippy::too_many_lines)]
fn operator_routes() -> OperatorRoutes {
    let routes = OperatorRoutes::default()
        .route(
            ROUTE_CLEANUP,
            get(get_cleanup_settings).put(update_cleanup_settings),
        )
        .route(ROUTE_CLEANUP_RUNS, get(list_cleanup_runs))
        .route(ROUTE_CLEANUP_RUN, get(get_cleanup_run).post(run_cleanup))
        .route(ROUTE_CLEANUP_ACCOUNTS, get(list_cleanup_accounts))
        .route(ROUTE_LIBRARY_SCAN, get(scan_status).post(start_scan))
        .route(
            ROUTE_LIBRARY_SCAN_REVIEW,
            get(list_scan_review).post(apply_scan_review),
        )
        .route(ROUTE_LIBRARY_SCAN_REVIEW_ITEM, get(get_scan_review_item))
        .route(ROUTE_LIBRARY_SCAN_REVIEW_FILES, get(list_scan_review_files))
        .route(ROUTE_LIBRARY_SCAN_REVIEW_SEARCH, post(search_scan_review))
        .route(
            ROUTE_DOWNLOAD_SETTINGS,
            get(get_download_settings).put(update_download_settings),
        )
        .route(ROUTE_APPLY_CUTOFF, post(apply_cutoff))
        .route(
            ROUTE_SETUP_STATUS,
            get(get_setup_status).put(complete_setup),
        )
        .route(
            ROUTE_METADATA_SETTINGS,
            get(get_metadata_settings).put(update_metadata_settings),
        )
        .route(ROUTE_METADATA_SETTINGS_TEST, post(test_metadata_settings))
        .route(
            ROUTE_PLEX_SETTINGS,
            get(get_plex_settings).put(update_plex_settings),
        )
        .route(ROUTE_PLEX_SETTINGS_TEST, post(test_plex_settings))
        .route(ROUTE_PLEX_SETTINGS_SECTIONS, post(list_plex_sections))
        .route(
            ROUTE_JELLYFIN_SETTINGS,
            get(jellyfin_settings::get_jellyfin_settings)
                .put(jellyfin_settings::update_jellyfin_settings),
        )
        .route(
            ROUTE_JELLYFIN_SETTINGS_TEST,
            post(jellyfin_settings::test_jellyfin_settings),
        )
        .route(ROUTE_SECURITY_STATUS, get(get_security_status))
        .route(
            ROUTE_WEBHOOKS_SETTINGS,
            get(get_webhooks_settings).put(update_webhooks_settings),
        )
        .route(
            ROUTE_RECONCILE_SETTINGS,
            get(get_reconcile_settings).put(update_reconcile_settings),
        )
        .route(
            ROUTE_INDEXER_SETTINGS,
            get(get_indexer_settings).put(update_indexer_settings),
        )
        .route(
            ROUTE_BROWSE_SETTINGS,
            get(get_browse_settings).put(update_browse_settings),
        )
        .route(ROUTE_INDEXERS, get(list_indexers).post(create_indexer))
        .route(
            ROUTE_INDEXER_BY_ID,
            patch(update_indexer).delete(delete_indexer),
        )
        .route(ROUTE_INDEXER_TEST, post(test_indexer))
        .route(ROUTE_INDEXER_TEST_UNSAVED, post(test_unsaved_indexer))
        .route(
            ROUTE_DOWNLOAD_CLIENTS,
            get(list_download_clients).post(create_download_client),
        )
        .route(
            ROUTE_DOWNLOAD_CLIENT_BY_ID,
            patch(update_download_client).delete(delete_download_client),
        )
        .route(ROUTE_DOWNLOAD_CLIENT_TEST, post(test_download_client))
        .route(
            ROUTE_DOWNLOAD_CLIENT_TEST_UNSAVED,
            post(test_unsaved_download_client),
        )
        .route(ROUTE_SEARCH, get(search))
        .route(ROUTE_GRAB, post(grab))
        .route(ROUTE_QUEUE, get(list_queue))
        .route(
            ROUTE_QUEUE_BY_ID,
            get(get_queue_item).delete(remove_queue_item),
        )
        .route(ROUTE_QUEUE_PAUSE, post(pause_queue_item))
        .route(ROUTE_QUEUE_RESUME, post(resume_queue_item))
        .route(ROUTE_MOVIES, get(list_movies).post(add_movie))
        .route(ROUTE_MOVIE_LOOKUP, get(lookup_movies))
        .route(ROUTE_MOVIE_LOOKUP_TMDB, get(lookup_movie_detail))
        .route(ROUTE_MOVIE_LOOKUP_IMDB, get(lookup_movie_by_imdb))
        .route(
            ROUTE_MOVIE_BY_ID,
            get(get_movie).patch(update_movie).delete(delete_movie),
        )
        .route(ROUTE_MOVIE_HISTORY, get(movie_history))
        .route(ROUTE_MOVIE_ACQUISITION, get(movie_acquisition))
        .route(ROUTE_MOVIE_REFRESH, post(refresh_movie))
        .route(ROUTE_MOVIE_SEARCH, post(search_movie))
        .route(ROUTE_MOVIE_SEARCH_MISSING, post(search_movie_missing))
        .route(ROUTE_MOVIE_GRAB, post(grab_release))
        .route(ROUTE_MOVIE_FILES, get(list_movie_files))
        .route(
            ROUTE_MOVIE_FILE_BY_ID,
            axum::routing::delete(delete_movie_file),
        )
        .route(ROUTE_MOVIE_PLEX_LINK, get(plex_links::movie_plex_link))
        .route(ROUTE_FS_BROWSE, get(browse))
        .route(
            ROUTE_ROOT_FOLDERS,
            get(list_root_folders).post(create_root_folder),
        )
        .route(
            ROUTE_ROOT_FOLDER_BY_ID,
            get(get_root_folder).delete(delete_root_folder),
        )
        .route(ROUTE_ROOT_FOLDER_ACCEPT_COPIES, post(accept_copies))
        .route(
            ROUTE_QUALITY_PROFILES,
            get(list_quality_profiles).post(create_quality_profile),
        )
        .route(
            ROUTE_QUALITY_PROFILE_BY_ID,
            get(get_quality_profile)
                .put(update_quality_profile)
                .delete(delete_quality_profile),
        )
        .route(ROUTE_WEBHOOKS, get(list_webhooks).post(create_webhook))
        .route(
            ROUTE_WEBHOOK_BY_ID,
            get(get_webhook)
                .patch(update_webhook)
                .delete(delete_webhook),
        )
        .route(ROUTE_WEBHOOK_TEST, post(test_webhook))
        .route(ROUTE_WEBHOOK_RECENT, get(recent_webhook))
        .route(ROUTE_ACTIVITY, get(list_activity))
        .route(
            ROUTE_ACTIVITY_DAYS,
            get(activity_routes::list_activity_days),
        )
        .route(ROUTE_BLOCKLIST, get(list_blocklist))
        .route(
            ROUTE_BLOCKLIST_BY_RELEASE,
            axum::routing::delete(delete_blocklist_entry),
        );

    // Series surface — registered behind the same operator-auth layer. Static
    // `/api/series/lookup` is added before the `/api/series/{id}` dynamic route
    // so the literal segment wins the match. `/api/calendar` shares this layer.
    let routes = routes
        .route(ROUTE_HOME, get(home_routes::home))
        .route(ROUTE_DOWNLOADS, get(home_routes::downloads))
        .route(
            ROUTE_LIBRARY_SEARCH,
            get(library_search_routes::search_library),
        )
        .route(ROUTE_SERIES, get(list_series).post(add_series))
        .route(ROUTE_SERIES_LOOKUP, get(lookup_series))
        .route(
            ROUTE_SERIES_BY_ID,
            get(get_series).patch(update_series).delete(delete_series),
        )
        .route(ROUTE_SERIES_SEASON, patch(set_season_monitored))
        .route(ROUTE_SERIES_EPISODES, get(list_episodes))
        .route(ROUTE_SERIES_EPISODE, patch(set_episode_monitored))
        .route(ROUTE_SERIES_EPISODE_FILES, get(list_episode_files))
        .route(ROUTE_SERIES_OWNED_FILES, get(series_owned_files))
        .route(ROUTE_EPISODE_ACQUISITION, get(episode_acquisition))
        .route(
            ROUTE_SERIES_EPISODE_FILE_BY_ID,
            axum::routing::delete(delete_episode_file),
        )
        .route(ROUTE_SERIES_SEARCH, post(search_series))
        .route(ROUTE_SERIES_SEARCH_MISSING, post(search_series_missing))
        .route(ROUTE_SERIES_SEASON_SEARCH, post(search_season))
        .route(ROUTE_SERIES_EPISODE_SEARCH, post(search_episode))
        .route(ROUTE_SERIES_GRAB, post(grab_series))
        .route(ROUTE_SERIES_SEASON_GRAB, post(grab_season))
        .route(ROUTE_SERIES_EPISODE_GRAB, post(grab_episode))
        .route(ROUTE_SERIES_HISTORY, get(series_history))
        .route(ROUTE_SERIES_REFRESH, post(refresh_series))
        .route(ROUTE_SERIES_ALIASES, axum::routing::put(set_series_aliases))
        .route(ROUTE_SERIES_PLEX_LINK, get(plex_links::series_plex_link))
        .route(ROUTE_CALENDAR, get(calendar))
        .route(
            ROUTE_CALENDAR_TOKENS,
            get(list_calendar_tokens).post(create_calendar_token),
        )
        .route(
            ROUTE_CALENDAR_TOKEN_BY_ID,
            axum::routing::delete(revoke_calendar_token),
        );

    // Music surface — registered behind the same operator-auth layer. Static
    // `/api/artists/lookup` is added before the `/api/artists/{id}` dynamic route
    // so the literal segment wins the match. The metadata-profile CRUD shares
    // this layer.
    let routes = routes
        .route(ROUTE_ARTISTS, get(list_artists).post(add_artist))
        .route(ROUTE_ARTIST_LOOKUP, get(lookup_artists))
        .route(
            ROUTE_ARTIST_BY_ID,
            get(get_artist).patch(update_artist).delete(delete_artist),
        )
        .route(ROUTE_ARTIST_HISTORY, get(artist_history))
        .route(ROUTE_ARTIST_SEARCH, post(search_artist))
        .route(ROUTE_ARTIST_SEARCH_MISSING, post(search_artist_missing))
        .route(ROUTE_ARTIST_ALBUMS, post(add_to_artist))
        .route(
            ROUTE_ARTIST_STUDIO_ALBUMS,
            post(music_handlers::get_studio_albums),
        )
        .route(ROUTE_ARTIST_ALBUM, patch(set_album_monitored))
        .route(ROUTE_ARTIST_ALBUM_TRACK, patch(set_track_monitored))
        .route(ROUTE_ARTIST_ALBUM_SEARCH, post(search_album))
        .route(ROUTE_ARTIST_ALBUM_GRAB, post(grab_album))
        .route(ROUTE_ARTIST_PLEX_LINK, get(plex_links::artist_plex_link))
        .route(ROUTE_ALBUMS, get(list_albums))
        .route(ROUTE_ALBUM_LOOKUP, get(lookup_albums))
        .route(
            ROUTE_ALBUMS_SEARCH_MISSING,
            post(crate::music_routes::search_all::search_all_missing),
        )
        .route(ROUTE_ALBUM_BY_ID, get(get_album).delete(delete_album))
        .route(ROUTE_ALBUM_REFRESH, post(refresh_album))
        .route(ROUTE_ALBUM_ACQUISITION, get(album_acquisition))
        .route(ROUTE_ALBUM_SEARCH_MISSING, post(search_album_missing))
        .route(ROUTE_ALBUM_MANUAL_IMPORT, get(list_manual_import_downloads))
        .route(
            ROUTE_ALBUM_MANUAL_IMPORT_DOWNLOAD,
            get(list_manual_import_files).post(manual_import),
        )
        .route(ROUTE_ALBUM_FILES, get(list_album_files))
        .route(
            ROUTE_ALBUM_FILE_BY_ID,
            axum::routing::delete(delete_album_file),
        )
        .route(ROUTE_ALBUM_PLEX_LINK, get(plex_links::album_plex_link))
        .route(
            ROUTE_METADATA_PROFILES,
            get(list_metadata_profiles).post(create_metadata_profile),
        )
        .route(
            ROUTE_METADATA_PROFILE_BY_ID,
            patch(update_metadata_profile).delete(delete_metadata_profile),
        );

    // Request-admin surface — registered behind the same operator-auth layer as
    // the rest of the operator surface: it authenticates an admin api key OR an
    // admin `cider_session`, and a non-admin (request-portal-tier) session is
    // rejected by the admin gate. The request portal's own `/api/request/*`
    // routes stay a separate surface. The boundary tests assert a non-admin
    // session never reaches these routes.
    routes
        .route(
            ROUTE_ADMIN_REQUESTS,
            get(crate::request_routes::admin::list_requests),
        )
        .route(
            ROUTE_ADMIN_REQUEST_APPROVE,
            post(crate::request_routes::admin::approve_request),
        )
        .route(
            ROUTE_ADMIN_REQUEST_DECLINE,
            post(crate::request_routes::admin::decline_request),
        )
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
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
