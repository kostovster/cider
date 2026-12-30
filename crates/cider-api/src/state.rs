//! Shared Axum state for the authenticated `/api` surface.
//!
//! `/ready` keeps using [`Pool`] as its state type; [`ApiState`] implements
//! [`FromRef`] for `Pool` so a single router can serve both.

use std::sync::Arc;

use axum::extract::FromRef;
use cider_common::auth::pepper::MIN_PEPPER_LEN;
use cider_common::auth::ratelimit::LoginRateLimiter;
use cider_common::settings_validation::EgressPolicy;
use cider_events::EventBus;
use cider_import::AdoptionLock;
use cider_storage::{Pool, Storage};
use zeroize::Zeroizing;

use crate::artwork::ArtworkCache;
use crate::config_routes::cleanup::CleanupPort;
use crate::config_routes::library_scan::decision::ReviewDecisionLock;
use crate::config_routes::library_scan::port::ScanReviewExecutor;
use crate::credential_probe::CredentialProbe;
use crate::folder::FolderJudge;
use crate::hardlinks::Hardlinks;
use crate::movie_routes::MovieLibrary;
use crate::music_routes::ArtistLibrary;
use crate::ready::BootId;
use crate::request_routes::{BrowseProvider, RequestOps};
use crate::restart::RestartTrigger;
use crate::router::RouterDeps;
use crate::scan_live::ScanLive;
use crate::series_routes::SeriesLibrary;
use crate::subtitles_live::SubtitlesLive;
use crate::trust::TrustConfig;
use crate::ws::EventHub;

/// Webhook SSRF policy threaded from the webhooks settings row's `allow_private`.
///
/// Decides whether the create / update / test routes permit private (LAN)
/// subscriber targets; loopback / link-local / cloud-metadata literals stay
/// rejected regardless.
///
/// It holds the process-wide live [`EgressPolicy`] cell, so the write boundary and the dial
/// can never disagree about what the operator opted into.
#[derive(Debug, Clone)]
pub struct WebhookPolicy {
    egress: EgressPolicy,
}

impl WebhookPolicy {
    /// Wrap the process-wide egress cell for [`FromRef`] extraction.
    #[must_use]
    pub const fn new(egress: EgressPolicy) -> Self {
        Self { egress }
    }

    /// Whether private (RFC 1918 / ULA / CGN) targets pass validation right now.
    #[must_use]
    pub fn allow_private(&self) -> bool {
        self.egress.allow_private()
    }

    /// The shared cell itself, for the probe seams that guard a dial against a
    /// policy rather than a flag.
    #[must_use]
    pub fn egress(&self) -> EgressPolicy {
        self.egress.clone()
    }

    /// Publish a newly-persisted opt-in to every seam sharing the cell. Called
    /// only after the row is stored, so a failed write never swaps the policy the
    /// running process enforces.
    pub fn set_allow_private(&self, allow_private: bool) {
        self.egress.set_allow_private(allow_private);
    }
}

/// Read-only posture of the server's file-backed secrets, extracted from
/// [`ApiState`] for `GET /api/security-status` via [`FromRef`].
///
/// The endpoint reports presence + provenance, never the value.
#[derive(Debug, Clone)]
pub struct SecurityStatus {
    /// Whether an api-key HMAC pepper is resolved and in use.
    pub api_key_pepper_present: bool,
    /// How the pepper was resolved: `"generated"` or `"loaded"`.
    pub api_key_pepper_source: String,
}

impl Default for SecurityStatus {
    /// The posture router unit tests boot with: no pepper resolved.
    fn default() -> Self {
        Self {
            api_key_pepper_present: false,
            api_key_pepper_source: "loaded".to_owned(),
        }
    }
}

/// Server-side api-key signing key, shared by the auth middleware.
///
/// Holds at least [`MIN_PEPPER_LEN`] bytes: building one from a shorter key
/// fails with [`ShortSigningKey`]. The key bytes are zeroized when the last
/// clone drops.
#[derive(Clone)]
pub struct ApiKeyVerifier {
    hmac_key: Arc<Zeroizing<Vec<u8>>>,
}

impl ApiKeyVerifier {
    /// The key bytes, at least [`MIN_PEPPER_LEN`] of them.
    #[must_use]
    pub fn hmac_key(&self) -> &[u8] {
        &self.hmac_key
    }
}

impl TryFrom<Zeroizing<Vec<u8>>> for ApiKeyVerifier {
    type Error = ShortSigningKey;

    /// A verifier over `hmac_key`. The key buffer is zeroized on drop, a
    /// refused key included.
    ///
    /// # Errors
    /// [`ShortSigningKey`] when `hmac_key` is shorter than [`MIN_PEPPER_LEN`]
    /// bytes.
    fn try_from(hmac_key: Zeroizing<Vec<u8>>) -> Result<Self, Self::Error> {
        if hmac_key.len() < MIN_PEPPER_LEN {
            Err(ShortSigningKey)
        } else {
            Ok(Self {
                hmac_key: Arc::new(hmac_key),
            })
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
impl ApiKeyVerifier {
    /// A verifier over a copy of `key`, for tests that sign with a constant
    /// key. Behind the `test-util` feature, which no production build enables.
    ///
    /// # Errors
    /// [`ShortSigningKey`] when `key` is shorter than [`MIN_PEPPER_LEN`] bytes.
    pub fn from_test_key(key: &[u8]) -> Result<Self, ShortSigningKey> {
        Self::try_from(Zeroizing::new(key.to_vec()))
    }
}

/// An api-key signing key shorter than [`MIN_PEPPER_LEN`] bytes, which
/// [`ApiKeyVerifier`] refuses.
#[derive(Debug, thiserror::Error)]
#[error("the api-key signing key is shorter than {} bytes", MIN_PEPPER_LEN)]
pub struct ShortSigningKey;

/// Axum state for the authenticated `/api` routes plus the `/ws` channel.
///
/// `movies` is the [`MovieLibrary`] port the movie routes drive (the
/// composition root wires a `cider-import` `MovieService` behind it);
/// `event_bus` is the running webhook delivery bus the
/// `/api/webhooks/{id}/test` and `/recent` routes read for delivery + health.
/// Both are `Arc`-shared so [`ApiState`] stays cheap to clone.
#[derive(Clone, FromRef)]
pub struct ApiState {
    /// Persistence facade (encryptor-bound repos + api-key repo).
    pub storage: Storage,
    /// App-scoped cache of live indexer / download-client adapters,
    /// threaded to every [`SearchService`](cider_search::SearchService) the
    /// search / queue / grab routes build so adapters are reused across requests.
    pub adapter_cache: cider_search::AdapterCache,
    /// Api-key signing key for the auth middleware.
    pub verifier: ApiKeyVerifier,
    /// Live-event broadcast hub the `/ws` handler subscribes to.
    pub events: EventHub,
    /// The last round of hard-link checks, which the root-folder routes and Home
    /// read and a change of a download client or root folder asks to repeat.
    pub hardlinks: Hardlinks,
    /// What the running library scan waits for and how far it got in each root
    /// folder, which the scan status and Home show.
    pub scan_live: ScanLive,
    /// What the making of subtitles last said of itself, which the subtitle
    /// routes and Home show; a save of its settings wakes it.
    pub subtitles_live: SubtitlesLive,
    /// The judge of the library folders, which the root-folder routes, Home and
    /// the scan engine share.
    pub folder_judge: FolderJudge,
    /// Movie-library orchestrator port the `/api/movies` routes drive. Unwired
    /// when no TMDB key is configured (the routes then fail closed with a `503`).
    pub movies: Option<Arc<dyn MovieLibrary>>,
    /// Watched-media cleanup port the `/api/cleanup/run` +
    /// `GET /api/cleanup/accounts` routes drive (the composition root wires the
    /// Plex client behind it). The settings + runs routes talk to storage
    /// directly and do not use it.
    pub cleanup: Arc<dyn CleanupPort>,
    /// Scan-review adoption port the `POST /api/library/scan/review` adopt
    /// action drives (the composition root wires the scan collaborators behind
    /// it). Start / status / review-list talk to storage directly and do
    /// not use it; `skip` is storage-only.
    pub scan_review_executor: Arc<dyn ScanReviewExecutor>,
    /// The turn `POST /api/library/scan/review` decisions take, one at a time.
    pub scan_review_decisions: ReviewDecisionLock,
    /// Series-library orchestrator port the `/api/series` + `/api/calendar`
    /// routes drive. Unwired when no series-metadata provider is configured (the
    /// routes then fail closed), mirroring the movie surface.
    pub series: Option<Arc<dyn SeriesLibrary>>,
    /// Artist-library orchestrator port the `/api/artists` routes drive. Unwired
    /// when no music-metadata provider is configured (the routes then fail
    /// closed with a `503`), mirroring the movie / series surfaces.
    pub artists: Option<Arc<dyn ArtistLibrary>>,
    /// The library's one adoption lock, whose turn the delete of a song's file
    /// from disk takes.
    pub adoptions: AdoptionLock,
    /// Running webhook delivery bus the `/api/webhooks` test/recent routes read.
    pub event_bus: Arc<EventBus>,
    /// Webhook SSRF policy the create / update / test routes validate against.
    pub webhook_policy: WebhookPolicy,
    /// Artwork proxy + on-disk cache backing `GET /api/artwork`. Reachable
    /// by both the operator admin SPA and the public request portal via
    /// `require_either`.
    pub artwork: ArtworkCache,
    /// Trusted-proxy prefixes + cookie-secure override. Drives both the
    /// `Secure` cookie decision and the login throttle's client-IP resolution.
    pub trust: TrustConfig,
    /// Per-IP throttle for `POST /api/login` admin password attempts,
    /// shared across requests so lockout state accumulates for one router.
    #[from_ref(skip)]
    pub login_rate_limiter: Arc<LoginRateLimiter>,
    /// The one-time bootstrap token; `POST /api/bootstrap` requires it while no
    /// credentialed admin exists.
    #[from_ref(skip)]
    pub bootstrap_token: Option<Arc<String>>,
    /// Request-orchestration collaborators: the composite port the
    /// request / admin handlers build a `RequestService` from. `None` when no
    /// metadata provider is configured — the request endpoints then fail closed
    /// with a `503`, mirroring the movie / series surfaces.
    pub request_ops: Option<Arc<dyn RequestOps>>,
    /// Metadata-discovery port the public `/api/request/browse/*` routes drive.
    /// `None` when no metadata provider is configured — browse then fails closed
    /// with a `503`, mirroring `request_ops`.
    pub browse: Option<Arc<dyn BrowseProvider>>,
    /// The credential probes the metadata, Plex and Jellyfin settings PUT and
    /// `/test` handlers run, and the Test of the subtitle settings.
    pub probe: Arc<dyn CredentialProbe>,
    /// Read-only secret posture surfaced by `GET /api/security-status`.
    pub security_status: SecurityStatus,
    /// The in-place restart a handler asks for.
    pub restart: RestartTrigger,
    /// This process's id, served by `/ready`.
    pub boot_id: BootId,
}

impl ApiState {
    /// Shared state over `deps`, the login throttle and the bootstrap token.
    #[must_use]
    pub fn new(
        deps: RouterDeps,
        login_rate_limiter: Arc<LoginRateLimiter>,
        bootstrap_token: Option<Arc<String>>,
    ) -> Self {
        let RouterDeps {
            storage,
            verifier,
            service_name: _,
            version: _,
            events,
            hardlinks,
            scan_live,
            subtitles_live,
            folder_judge,
            adapter_cache,
            movies,
            cleanup,
            scan_review_executor,
            scan_review_decisions,
            series,
            artists,
            adoptions,
            event_bus,
            egress,
            trust,
            artwork,
            request_ops,
            browse,
            probe,
            security_status,
            restart,
        } = deps;
        Self {
            storage,
            adapter_cache,
            verifier,
            events,
            hardlinks,
            scan_live,
            subtitles_live,
            folder_judge,
            movies,
            cleanup,
            scan_review_executor,
            scan_review_decisions,
            series,
            artists,
            adoptions,
            event_bus,
            webhook_policy: WebhookPolicy::new(egress),
            artwork,
            trust,
            login_rate_limiter,
            bootstrap_token,
            request_ops,
            browse,
            probe,
            security_status,
            restart,
            boot_id: BootId::new(),
        }
    }
}

impl FromRef<ApiState> for Pool {
    fn from_ref(state: &ApiState) -> Self {
        state.storage.pool().clone()
    }
}

#[cfg(test)]
mod test {
    use cider_common::auth::api_key::{GeneratedApiKey, verify_api_key};
    use zeroize::Zeroizing;

    use super::{ApiKeyVerifier, MIN_PEPPER_LEN, ShortSigningKey};

    #[test]
    fn a_key_below_the_signing_key_floor_builds_no_verifier() {
        for len in [0, MIN_PEPPER_LEN - 1] {
            assert!(
                matches!(
                    ApiKeyVerifier::try_from(Zeroizing::new(vec![7; len])),
                    Err(ShortSigningKey)
                ),
                "a {len}-byte signing key builds no verifier",
            );
        }
    }

    #[test]
    fn a_key_at_the_signing_key_floor_builds_a_verifier_over_its_bytes() {
        let verifier = ApiKeyVerifier::try_from(Zeroizing::new(vec![7; MIN_PEPPER_LEN]))
            .expect("a signing key at the floor builds a verifier");
        assert_eq!(
            vec![7; MIN_PEPPER_LEN].as_slice(),
            verifier.hmac_key(),
            "the verifier signs with the key it was built from",
        );
    }

    #[test]
    fn a_verifier_verifies_the_api_keys_it_signs() {
        let verifier = ApiKeyVerifier::try_from(Zeroizing::new(vec![7; MIN_PEPPER_LEN]))
            .expect("a signing key at the floor builds a verifier");
        let minted = GeneratedApiKey::mint(verifier.hmac_key());
        assert!(
            verify_api_key(&minted.plaintext, &minted.key_hash, verifier.hmac_key()),
            "a key minted under the verifier's key verifies under it",
        );
    }
}
