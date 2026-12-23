//! The credential probes the metadata, Plex and Jellyfin settings routes run.

use std::time::Duration;

use async_trait::async_trait;
use cider_api::config_routes::plex_settings::{PlexSectionKind, PlexSectionView};
use cider_api::{CredentialProbe, ProbeError};
use cider_core::MediaType;
use cider_http::egress::EgressRefused;
use cider_http::error::HttpError;
use cider_mediaserver::{JellyfinError, PlexError, PlexSection};
use cider_metadata::{MetadataError, MovieMetadataProviderCore};
use cider_search::AdapterCache;
use cider_storage::{JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate};

use crate::config::{CiderdConfig, JellyfinBlock, MetadataConfig, PlexBlock};
use crate::movies;

const PLEX_PROBE_DEADLINE: Duration = Duration::from_secs(20);

const PLEX_AUTH_FAILED: &str = "could not authenticate to Plex with the supplied credentials";
const PLEX_PROBE_NOT_FOUND: &str = "nothing at this URL answers as a Plex server (404 on its \
     token check); use the server's own address, such as http://host:32400, without a /web path";
const PLEX_LISTING_NOT_FOUND: &str = "the server has no Plex library listing at this URL";
const PLEX_REDIRECTED: &str = "This address redirects. Use the server's own address, such as \
     http://host:32400, or use https:// if the server redirects there.";
const PLEX_UNREACHABLE: &str = "Could not reach a Plex server at this address. \
     Check the address and that Plex is running.";
const PLEX_REJECTED: &str = "Plex refused the request. Check the address and the token.";
const PLEX_LISTING_UNREADABLE: &str = "Plex answered, but cider could not read its library list.";

/// Probes candidate provider, Plex and Jellyfin credentials against the live
/// services, without storing anything.
pub struct Prober {
    config: CiderdConfig,
    adapter_cache: AdapterCache,
    #[cfg(test)]
    jellyfin_probe_deadline: Option<Duration>,
    plex_probe_deadline: Duration,
}

impl Prober {
    /// A prober dialling through `adapter_cache`'s egress policy.
    #[must_use]
    pub fn new(config: CiderdConfig, adapter_cache: AdapterCache) -> Self {
        Self {
            config,
            adapter_cache,
            #[cfg(test)]
            jellyfin_probe_deadline: None,
            plex_probe_deadline: PLEX_PROBE_DEADLINE,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub const fn with_jellyfin_probe_deadline(mut self, deadline: Duration) -> Self {
        self.jellyfin_probe_deadline = Some(deadline);
        self
    }

    #[cfg(test)]
    #[must_use]
    pub const fn with_plex_probe_deadline(mut self, deadline: Duration) -> Self {
        self.plex_probe_deadline = deadline;
        self
    }

    async fn validate_metadata(&self, cfg: &MetadataConfig) -> Result<(), ProbeError> {
        // `build_*` gate on key presence (they return `None` when unconfigured),
        // so an absent key is simply "nothing to probe" — no separate guard.
        if let Some(tmdb) = movies::build_tmdb(&cfg.tmdb).map_err(ProbeError::new)? {
            map_metadata_probe("TMDB", tmdb.search_movie("cider", None).await)?;
        }
        movies::build_musicbrainz(&cfg.music).map_err(ProbeError::new)?;
        Ok(())
    }

    // Plex answers a refused token on `GET /:/prefs`; the check gives up as
    // unreachable at the probe deadline.
    async fn validate_plex(&self, block: &PlexBlock) -> Result<(), ProbeError> {
        let Some(client) =
            movies::build_plex(block, self.adapter_cache.policy()).map_err(ProbeError::new)?
        else {
            return Ok(());
        };
        self.within_deadline(client.check_auth())
            .await
            .map_err(map_plex_probe)
    }

    // A Plex call still unanswered at the probe deadline is an unreachable server.
    async fn within_deadline<T, F>(&self, call: F) -> Result<T, PlexError>
    where
        F: Future<Output = Result<T, PlexError>>,
    {
        tokio::time::timeout(self.plex_probe_deadline, call)
            .await
            .unwrap_or(Err(PlexError::Unreachable {
                source: HttpError::Timeout,
            }))
    }

    async fn validate_jellyfin(&self, block: &JellyfinBlock) -> Result<(), ProbeError> {
        let Some(client) = crate::movies::build_jellyfin(block, self.adapter_cache.policy())
            .map_err(ProbeError::new)?
        else {
            return Ok(());
        };
        #[cfg(test)]
        let client = match self.jellyfin_probe_deadline {
            Some(deadline) => client.with_probe_deadline(deadline),
            None => client,
        };
        client.check().await.map_err(map_jellyfin_probe)
    }
}

// Map a metadata provider probe result onto a [`ProbeError`]. A `401`
// (`AuthFailed`) is the canonical bad-credential message; any other failure is
// reported as unreachable so a broken credential is never persisted on a probe
// that could not confirm it.
fn map_metadata_probe<T>(
    provider: &str,
    result: Result<T, MetadataError>,
) -> Result<(), ProbeError> {
    match result {
        Ok(_) => Ok(()),
        Err(MetadataError::AuthFailed { .. }) => Err(ProbeError::new(format!(
            "could not authenticate to {provider} with the supplied credentials"
        ))),
        Err(err) => Err(ProbeError::new(format!(
            "could not reach {provider} to validate the supplied credentials: {err}"
        ))),
    }
}

// Render a failed Plex auth check as the plain sentence the operator reads:
// never a status, a response body or an error chain. An egress refusal reads
// as the guard's own text.
//
// Plex answers a missing or wrong token on `/:/prefs` with `401`, so a `404`
// there means nothing at the URL serves the Plex API — typically the web
// app's `/web` path or another site — not a token or library-section fault.
fn map_plex_probe(err: PlexError) -> ProbeError {
    plex_failure(err, PLEX_PROBE_NOT_FOUND)
}

fn plex_failure(err: PlexError, not_found: &str) -> ProbeError {
    match err {
        PlexError::EgressRefused { source } => egress_failure(&source),
        PlexError::AuthFailed { .. } => ProbeError::new(PLEX_AUTH_FAILED),
        PlexError::NotFound { .. } => ProbeError::new(not_found),
        PlexError::Redirected => ProbeError::new(PLEX_REDIRECTED),
        PlexError::Unreachable { .. } => ProbeError::new(PLEX_UNREACHABLE),
        PlexError::Rejected { .. } => ProbeError::new(PLEX_REJECTED),
        PlexError::Other { .. } => {
            unreachable!("invariant: only building a Plex client fails as Other")
        }
    }
}

// Neither client follows a redirect, so the refused address is always the
// server's own.
fn egress_failure(refused: &EgressRefused) -> ProbeError {
    if refused.is_local() {
        ProbeError::local_network(refused.reason())
    } else {
        ProbeError::new(refused.reason())
    }
}

// Render a failed Jellyfin Test probe as the plain sentence the operator
// reads: never a status, a response body or an error chain.
// An egress refusal reads as the guard's own text.
fn map_jellyfin_probe(err: JellyfinError) -> ProbeError {
    match err {
        JellyfinError::EgressRefused { source } => egress_failure(&source),
        JellyfinError::Unreachable { .. } => ProbeError::new(
            "Could not reach a Jellyfin server at this address. \
             Check the address and that Jellyfin is running.",
        ),
        JellyfinError::Redirected => ProbeError::new(
            "This address redirects. Use the server's own address, \
             including its base path if Jellyfin has one (for example \
             http://host:8096/jellyfin), or use https:// if the server redirects there.",
        ),
        JellyfinError::NotFound { .. } => ProbeError::new(
            "Nothing at this address answers as a Jellyfin \
             server. Check the address and the base path, without a /web path.",
        ),
        JellyfinError::NotJellyfin => ProbeError::new(
            "The server at this address is not a Jellyfin server. \
             Use the server's own address, without a /web path.",
        ),
        JellyfinError::AuthFailed { .. } => ProbeError::new(
            "Jellyfin did not accept this API key. Create one \
             in Jellyfin under Dashboard, API Keys, and paste it here.",
        ),
        JellyfinError::Decode { .. } => {
            ProbeError::new("Jellyfin answered, but cider could not read its library list.")
        }
        JellyfinError::Rejected { .. } => {
            ProbeError::new("Jellyfin refused the request. Check the address and the API key.")
        }
        JellyfinError::Other { .. } => {
            ProbeError::new("cider could not build a request to Jellyfin from this API key.")
        }
    }
}

// Map a Plex library-listing failure onto a [`ProbeError`]: the sentences
// [`map_plex_probe`] reports, except a `404` and an unreadable listing, which
// are worded for the listing.
fn map_plex_listing(err: PlexError) -> ProbeError {
    match err {
        PlexError::Unreachable {
            source: HttpError::Decode(_) | HttpError::BodyTooLarge { .. },
        } => ProbeError::new(PLEX_LISTING_UNREADABLE),
        other => plex_failure(other, PLEX_LISTING_NOT_FOUND),
    }
}

fn to_section_view(section: PlexSection) -> PlexSectionView {
    PlexSectionView {
        key: section.key,
        title: section.title,
        kind: match section.kind {
            MediaType::Movies => PlexSectionKind::Movies,
            MediaType::Tv => PlexSectionKind::Series,
            MediaType::Music => PlexSectionKind::Music,
        },
    }
}

#[async_trait]
impl CredentialProbe for Prober {
    async fn probe_metadata(&self, settings: &MetadataSettingsUpdate) -> Result<(), ProbeError> {
        let mut cfg = self.config.metadata.clone();
        cfg.apply_settings(settings.clone());
        self.validate_metadata(&cfg).await
    }

    async fn probe_jellyfin(&self, settings: &JellyfinSettingsUpdate) -> Result<(), ProbeError> {
        self.validate_jellyfin(&JellyfinBlock::from(settings.clone()))
            .await
    }

    async fn probe_plex(&self, settings: &PlexSettingsUpdate) -> Result<(), ProbeError> {
        self.validate_plex(&PlexBlock::from(settings.clone())).await
    }

    async fn plex_sections(
        &self,
        settings: &PlexSettingsUpdate,
    ) -> Result<Vec<PlexSectionView>, ProbeError> {
        let Some(client) = movies::build_plex(
            &PlexBlock::from(settings.clone()),
            self.adapter_cache.policy(),
        )
        .map_err(ProbeError::new)?
        else {
            return Err(ProbeError::new(
                "set the Plex server URL and token to list its libraries",
            ));
        };
        let sections = self
            .within_deadline(client.sections())
            .await
            .map_err(map_plex_listing)?;
        Ok(sections.into_iter().map(to_section_view).collect())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::time::{Duration, Instant};

    use cider_api::CredentialProbe;
    use cider_common::config::SecretString;
    use cider_common::settings_validation::{
        EgressPolicy, JELLYFIN_URL_LABEL, PLEX_URL_LABEL, egress_block_reason,
    };
    use cider_http::egress::EgressGuard;
    use cider_http::error::MAX_RESPONSE_BODY_BYTES;
    use cider_mediaserver::{JELLYFIN_PROBE_DEADLINE, JellyfinError, PlexError};
    use cider_search::AdapterCache;
    use cider_storage::{JellyfinSettingsUpdate, MetadataSettingsUpdate, PlexSettingsUpdate};
    use cider_test_support::mocks::{JELLYFIN_API_KEY, jellyfin_mock};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{PLEX_PROBE_DEADLINE, Prober, map_jellyfin_probe, map_plex_probe};
    use crate::config::{CiderdConfig, MetadataConfig, TmdbBlock};

    fn metadata_settings(tmdb_api_key: Option<&str>) -> MetadataSettingsUpdate {
        MetadataSettingsUpdate {
            tmdb_api_key: tmdb_api_key.map(str::to_owned),
            tmdb_region: "US".to_owned(),
            musicbrainz_user_agent: None,
        }
    }

    fn plex_settings(url: &str, token: Option<&str>) -> PlexSettingsUpdate {
        PlexSettingsUpdate {
            url: Some(url.to_owned()),
            token: token.map(str::to_owned),
            movies_section: None,
            series_section: None,
            music_section: None,
        }
    }

    fn tmdb_block(base: &str, api_key: Option<&str>) -> TmdbBlock {
        TmdbBlock {
            api_key: api_key.map(|k| SecretString::new(k.to_owned())),
            region: "US".to_owned(),
            base_url: Some(format!("{base}/3/")),
            image_base_url: Some(format!("{base}/img/")),
        }
    }

    struct Rig {
        probe: Prober,
        config: CiderdConfig,
    }

    // A rig whose TMDB escape-hatch base points at `base` (a wiremock server);
    // the DB-sourced key is overlaid on each probe. Its Plex and Jellyfin
    // servers listen on loopback, which only the private egress opt-in lets
    // their clients dial.
    fn rig(base: &str) -> Rig {
        let config = CiderdConfig {
            metadata: MetadataConfig {
                tmdb: tmdb_block(base, None),
                ..MetadataConfig::default()
            },
            ..CiderdConfig::default()
        };
        Rig {
            probe: Prober::new(
                config.clone(),
                AdapterCache::with_policy(EgressPolicy::new(true)),
            ),
            config,
        }
    }

    // A candidate credential that the provider rejects (401) fails the probe, so
    // the PUT handler returns 400 and never persists: a bad credential never
    // lands in the row.
    #[tokio::test]
    async fn metadata_probe_rejects_a_tmdb_key_the_provider_401s() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .probe_metadata(&metadata_settings(Some("bad-key")))
            .await
            .expect_err("a 401 must reject the candidate");
        assert!(
            err.message().contains("authenticate to TMDB"),
            "message: {}",
            err.message()
        );
    }

    // A candidate credential the provider accepts (200) passes the probe, so the
    // PUT handler proceeds to persist and restart.
    #[tokio::test]
    async fn metadata_probe_accepts_a_tmdb_key_the_provider_200s() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/3/search/movie"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1, "results": [], "total_pages": 1, "total_results": 0
            })))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        rig.probe
            .probe_metadata(&metadata_settings(Some("good-key")))
            .await
            .expect("a 200 must accept the candidate");
    }

    // An absent key means "nothing to authenticate" — the probe passes without a
    // provider call (the zero-config seeded default is not an error).
    #[tokio::test]
    async fn metadata_probe_accepts_an_absent_key() {
        let rig = rig("http://127.0.0.1:1");
        rig.probe
            .probe_metadata(&metadata_settings(None))
            .await
            .expect("no key is nothing to authenticate");
    }

    #[tokio::test]
    async fn plex_probe_rejects_a_token_the_server_401s() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .probe_plex(&plex_settings(&server.uri(), Some("bad-token")))
            .await
            .expect_err("a 401 must reject the candidate");
        assert!(
            err.message().contains("authenticate to Plex"),
            "message: {}",
            err.message()
        );
    }

    // Plex answers a missing or wrong token on `/:/prefs` with 401; a 404 means
    // nothing at this URL serves the Plex API, so the message must say that and
    // not blame the token or call it a missing library section.
    #[tokio::test]
    async fn plex_probe_reports_a_url_that_serves_no_plex_api() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .probe_plex(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect_err("a 404 must reject the candidate");
        assert_eq!(
            "nothing at this URL answers as a Plex server (404 on its token check); \
             use the server's own address, such as http://host:32400, without a /web path",
            err.message()
        );
    }

    #[tokio::test]
    async fn plex_probe_accepts_a_token_the_server_200s() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        rig.probe
            .probe_plex(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect("a 200 must accept the candidate");
    }

    const PLEX_UNREACHABLE: &str = "Could not reach a Plex server at this address. \
                                    Check the address and that Plex is running.";

    async fn plex_probe_detail(url: &str) -> String {
        let rig = rig("http://127.0.0.1:1");
        rig.probe
            .probe_plex(&plex_settings(url, Some("good-token")))
            .await
            .expect_err("the probe must fail")
            .message()
            .to_owned()
    }

    async fn plex_prefs_answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/prefs"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn plex_probe_reports_an_unreachable_server_plainly() {
        assert_eq!(
            PLEX_UNREACHABLE,
            plex_probe_detail("http://127.0.0.1:1").await
        );
    }

    #[tokio::test]
    async fn plex_probe_reports_a_server_error_without_its_status() {
        let server = plex_prefs_answering(ResponseTemplate::new(500).set_body_string("boom")).await;
        let detail = plex_probe_detail(&server.uri()).await;
        assert_eq!(PLEX_UNREACHABLE, detail);
        assert!(
            !detail.contains("500") && !detail.contains("boom"),
            "no status or body in a detail: {detail}"
        );
    }

    #[tokio::test]
    async fn plex_probe_reports_a_refused_request_plainly() {
        let server = plex_prefs_answering(ResponseTemplate::new(403)).await;
        assert_eq!(
            "Plex refused the request. Check the address and the token.",
            plex_probe_detail(&server.uri()).await,
        );
    }

    #[tokio::test]
    async fn plex_probe_reports_a_redirect_plainly() {
        let server = plex_prefs_answering(
            ResponseTemplate::new(302).insert_header("Location", "https://plex.example/"),
        )
        .await;
        assert_eq!(
            "This address redirects. Use the server's own address, such as \
             http://host:32400, or use https:// if the server redirects there.",
            plex_probe_detail(&server.uri()).await,
        );
    }

    #[tokio::test]
    async fn plex_probe_reports_an_address_it_cannot_build_a_request_for() {
        assert_eq!(
            "invalid plex url: unsupported URL scheme `data`",
            plex_probe_detail("data:text/plain,plex").await,
        );
    }

    // A loopback server with local-network addresses not allowed is refused by
    // the guard before any dial; the operator reads the guard's own remedy.
    #[tokio::test]
    async fn plex_probe_passes_the_egress_guard_message_through() {
        let rig = rig("http://127.0.0.1:1");
        let refusing = Prober::new(
            rig.config.clone(),
            AdapterCache::with_policy(EgressPolicy::new(false)),
        );
        let url = "http://127.0.0.1:32400";
        let err = refusing
            .probe_plex(&plex_settings(url, Some("good-token")))
            .await
            .expect_err("the guard refuses a loopback server");
        assert_eq!(
            Some(err.message().to_owned()),
            egress_block_reason(url, false, PLEX_URL_LABEL),
        );
    }

    // The whole probe must answer before the API layer's 30 s request timeout
    // replaces its answer with the timeout error, so the operator reads the
    // probe's sentence instead of a timeout.
    #[test]
    fn plex_probe_deadline_stays_under_the_api_request_timeout() {
        // `REQUEST_TIMEOUT_SECS` in cider-api's `router.rs`, restated: the
        // router keeps it private, so the two have no compile-time link.
        let api_request_timeout = Duration::from_secs(30);
        assert!(
            PLEX_PROBE_DEADLINE < api_request_timeout,
            "{PLEX_PROBE_DEADLINE:?} must stay under {api_request_timeout:?}",
        );
    }

    // Real clock: a paused one would skip ahead through the stall. The token
    // check stalls 2 s against a 50 ms deadline, and the Test must read as
    // unreachable well inside 1 s.
    #[tokio::test]
    async fn plex_probe_against_a_stalled_server_reports_unreachable() {
        let server =
            plex_prefs_answering(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
                .await;
        let rig = rig("http://127.0.0.1:1");
        let probe = rig
            .probe
            .with_plex_probe_deadline(Duration::from_millis(50));

        let started = Instant::now();
        let err = probe
            .probe_plex(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect_err("the stalled probe fails");
        let elapsed = started.elapsed();

        assert_eq!(PLEX_UNREACHABLE, err.message());
        assert!(
            elapsed < Duration::from_secs(1),
            "the probe gave up at its deadline, not the server's: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn plex_sections_lists_the_server_libraries() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .and(query_param("X-Plex-Token", "good-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "Directory": [
                        {"key": "1", "title": "Movies", "type": "movie"},
                        {"key": "2", "title": "TV Shows", "type": "show"},
                        {"key": "3", "title": "Music", "type": "artist"},
                    ],
                },
            })))
            .expect(1)
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let sections = rig
            .probe
            .plex_sections(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect("the server lists its libraries");
        assert_eq!(
            serde_json::json!([
                {"key": "1", "title": "Movies", "kind": "movies"},
                {"key": "2", "title": "TV Shows", "kind": "series"},
                {"key": "3", "title": "Music", "kind": "music"},
            ]),
            serde_json::to_value(&sections).expect("sections serialize"),
        );
    }

    #[tokio::test]
    async fn plex_sections_reject_a_token_the_server_401s() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .plex_sections(&plex_settings(&server.uri(), Some("bad-token")))
            .await
            .expect_err("a 401 lists nothing");
        assert!(
            err.message().contains("authenticate to Plex"),
            "message: {}",
            err.message()
        );
    }

    #[tokio::test]
    async fn plex_sections_report_a_server_error_without_its_status() {
        let server =
            plex_listing_answering(ResponseTemplate::new(503).set_body_string("boom")).await;
        let detail = plex_sections_detail(&server.uri()).await;
        assert_eq!(PLEX_UNREACHABLE, detail);
        assert!(
            !detail.contains("503") && !detail.contains("boom"),
            "no status or body in a detail: {detail}"
        );
    }

    async fn plex_listing_answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    async fn plex_sections_detail(url: &str) -> String {
        let rig = rig("http://127.0.0.1:1");
        rig.probe
            .plex_sections(&plex_settings(url, Some("good-token")))
            .await
            .expect_err("the listing must fail")
            .message()
            .to_owned()
    }

    #[tokio::test]
    async fn plex_sections_report_an_unreachable_server_plainly() {
        assert_eq!(
            PLEX_UNREACHABLE,
            plex_sections_detail("http://127.0.0.1:1").await
        );
    }

    #[tokio::test]
    async fn plex_sections_report_a_refused_request_plainly() {
        let server = plex_listing_answering(ResponseTemplate::new(403)).await;
        assert_eq!(
            "Plex refused the request. Check the address and the token.",
            plex_sections_detail(&server.uri()).await,
        );
    }

    #[tokio::test]
    async fn plex_sections_report_a_redirect_plainly() {
        let server = plex_listing_answering(
            ResponseTemplate::new(302).insert_header("Location", "https://plex.example/"),
        )
        .await;
        assert_eq!(
            "This address redirects. Use the server's own address, such as \
             http://host:32400, or use https:// if the server redirects there.",
            plex_sections_detail(&server.uri()).await,
        );
    }

    #[tokio::test]
    async fn plex_sections_report_an_address_they_cannot_build_a_request_for() {
        assert_eq!(
            "invalid plex url: unsupported URL scheme `data`",
            plex_sections_detail("data:text/plain,plex").await,
        );
    }

    #[tokio::test]
    async fn plex_sections_report_an_unreadable_listing_plainly() {
        let server =
            plex_listing_answering(ResponseTemplate::new(200).set_body_string("not json")).await;
        assert_eq!(
            "Plex answered, but cider could not read its library list.",
            plex_sections_detail(&server.uri()).await,
        );
    }

    #[tokio::test]
    async fn plex_sections_report_an_oversized_listing_as_unreadable() {
        let oversize = "a".repeat(MAX_RESPONSE_BODY_BYTES + 1);
        let server =
            plex_listing_answering(ResponseTemplate::new(200).set_body_string(oversize)).await;
        assert_eq!(
            "Plex answered, but cider could not read its library list.",
            plex_sections_detail(&server.uri()).await,
        );
    }

    // Real clock: a paused one would skip ahead through the stall. The listing
    // stalls 2 s against a 50 ms deadline, and the pickers must read the
    // unreachable sentence well inside 1 s.
    #[tokio::test]
    async fn plex_sections_against_a_stalled_server_report_unreachable() {
        let server =
            plex_listing_answering(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
                .await;
        let rig = rig("http://127.0.0.1:1");
        let probe = rig
            .probe
            .with_plex_probe_deadline(Duration::from_millis(50));

        let started = Instant::now();
        let err = probe
            .plex_sections(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect_err("the stalled listing fails");
        let elapsed = started.elapsed();

        assert_eq!(PLEX_UNREACHABLE, err.message());
        assert!(
            elapsed < Duration::from_secs(1),
            "the listing gave up at its deadline, not the server's: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn plex_sections_pass_the_egress_guard_message_through() {
        let rig = rig("http://127.0.0.1:1");
        let refusing = Prober::new(
            rig.config.clone(),
            AdapterCache::with_policy(EgressPolicy::new(false)),
        );
        let url = "http://127.0.0.1:32400";
        let err = refusing
            .plex_sections(&plex_settings(url, Some("good-token")))
            .await
            .expect_err("the guard refuses a loopback server");
        assert_eq!(
            Some(err.message().to_owned()),
            egress_block_reason(url, false, PLEX_URL_LABEL),
        );
    }

    #[tokio::test]
    async fn plex_sections_report_a_missing_listing_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .plex_sections(&plex_settings(&server.uri(), Some("good-token")))
            .await
            .expect_err("a 404 lists nothing");
        assert_eq!(
            "the server has no Plex library listing at this URL",
            err.message()
        );
    }

    #[tokio::test]
    async fn plex_sections_need_a_url_and_token() {
        // Exclusive, not pooled: the test asserts nothing reached the server.
        let server = MockServer::builder().start().await;
        let rig = rig(&server.uri());
        let err = rig
            .probe
            .plex_sections(&plex_settings(&server.uri(), None))
            .await
            .expect_err("no token means no Plex server to list");
        assert!(
            err.message().contains("URL and token"),
            "message: {}",
            err.message()
        );
        let received = server
            .received_requests()
            .await
            .expect("request recording is on");
        assert!(received.is_empty(), "nothing was sent: {received:?}");
    }

    fn jellyfin_settings(url: &str, api_key: Option<&str>) -> JellyfinSettingsUpdate {
        JellyfinSettingsUpdate {
            url: Some(url.to_owned()),
            api_key: api_key.map(str::to_owned),
        }
    }

    const JELLYFIN_PRODUCT: &str = "Jellyfin Server";

    const UNREACHABLE: &str = "Could not reach a Jellyfin server at this address. \
                               Check the address and that Jellyfin is running.";

    async fn jellyfin_server(product: &str, listing: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/System/Info/Public"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ServerName": "cider-test",
                "Version": "12.2.0",
                "ProductName": product,
                "Id": "45341ea891e64e2ca1863e70a2801362",
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/Library/VirtualFolders"))
            .respond_with(listing)
            .mount(&server)
            .await;
        server
    }

    async fn jellyfin_probe_detail(server: &MockServer, api_key: &str) -> String {
        jellyfin_probe_detail_at(&server.uri(), api_key).await
    }

    async fn jellyfin_probe_detail_at(url: &str, api_key: &str) -> String {
        let rig = rig("http://127.0.0.1:1");
        rig.probe
            .probe_jellyfin(&jellyfin_settings(url, Some(api_key)))
            .await
            .expect_err("the probe must fail")
            .message()
            .to_owned()
    }

    const NOT_FOUND: &str = "Nothing at this address answers as a Jellyfin server. \
                             Check the address and the base path, without a /web path.";

    #[tokio::test]
    async fn jellyfin_probe_reports_a_missing_server_as_not_found() {
        let server = MockServer::start().await;
        assert_eq!(
            NOT_FOUND,
            jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await,
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_reports_an_unreadable_library_list() {
        let server = jellyfin_server(
            JELLYFIN_PRODUCT,
            ResponseTemplate::new(200).set_body_string("<html>not a library list</html>"),
        )
        .await;
        assert_eq!(
            "Jellyfin answered, but cider could not read its library list.",
            jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await,
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_reports_a_refused_request() {
        let server = jellyfin_server(JELLYFIN_PRODUCT, ResponseTemplate::new(400)).await;
        assert_eq!(
            "Jellyfin refused the request. Check the address and the API key.",
            jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await,
        );
    }

    // Below the write boundary nothing stops an address that is not http(s);
    // the probe builds no client and names the scheme.
    #[tokio::test]
    async fn jellyfin_probe_reports_an_address_it_cannot_build_a_request_for() {
        assert_eq!(
            "invalid jellyfin url: unsupported URL scheme `data`",
            jellyfin_probe_detail_at("data:text/plain,jellyfin", JELLYFIN_API_KEY).await,
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_rejects_a_key_the_server_401s() {
        let server = jellyfin_server(JELLYFIN_PRODUCT, ResponseTemplate::new(401)).await;
        let detail = jellyfin_probe_detail(&server, "bad-key").await;
        assert_eq!(
            "Jellyfin did not accept this API key. Create one in Jellyfin under \
             Dashboard, API Keys, and paste it here.",
            detail,
        );
        assert!(
            !detail.contains("401") && !detail.contains("HTTP"),
            "no status in a detail: {detail}"
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_reports_a_redirect_as_a_base_path_problem() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/System/Info/Public"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "../../jellyfin/web/"),
            )
            .mount(&server)
            .await;
        assert_eq!(
            "This address redirects. Use the server's own address, including its base \
             path if Jellyfin has one (for example http://host:8096/jellyfin), or use \
             https:// if the server redirects there.",
            jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await,
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_reports_a_server_that_is_not_jellyfin() {
        let server = jellyfin_server("Emby Server", ResponseTemplate::new(200)).await;
        assert_eq!(
            "The server at this address is not a Jellyfin server. Use the server's own \
             address, without a /web path.",
            jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await,
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_reports_an_unreachable_server_plainly() {
        let rig = rig("http://127.0.0.1:1");
        let err = rig
            .probe
            .probe_jellyfin(&jellyfin_settings(
                "http://127.0.0.1:1",
                Some(JELLYFIN_API_KEY),
            ))
            .await
            .expect_err("nothing listens on port 1");
        assert_eq!(UNREACHABLE, err.message());
    }

    // A loopback server with local-network addresses not allowed is refused by
    // the guard before any dial; the operator reads the guard's own remedy, not
    // "could not reach".
    #[tokio::test]
    async fn jellyfin_probe_passes_the_egress_guard_message_through() {
        let rig = rig("http://127.0.0.1:1");
        let refusing = Prober::new(
            rig.config.clone(),
            AdapterCache::with_policy(EgressPolicy::new(false)),
        );
        let url = "http://127.0.0.1:8096";
        let err = refusing
            .probe_jellyfin(&jellyfin_settings(url, Some(JELLYFIN_API_KEY)))
            .await
            .expect_err("the guard refuses a loopback server");
        assert_eq!(
            Some(err.message().to_owned()),
            egress_block_reason(url, false, JELLYFIN_URL_LABEL),
        );
        assert!(
            err.message().contains("Allow local-network addresses"),
            "the detail names the local-network switch: {}",
            err.message()
        );
    }

    #[tokio::test]
    async fn jellyfin_probe_accepts_a_valid_key() {
        let server = jellyfin_mock().await;
        let rig = rig("http://127.0.0.1:1");
        rig.probe
            .probe_jellyfin(&jellyfin_settings(&server.uri(), Some(JELLYFIN_API_KEY)))
            .await
            .expect("the server accepts the key");
    }

    // The whole probe must answer before the API layer's 30 s request timeout
    // replaces its answer with the timeout error, so the operator reads the
    // probe's sentence instead of a timeout.
    #[test]
    fn jellyfin_probe_deadline_stays_under_the_api_request_timeout() {
        // `REQUEST_TIMEOUT_SECS` in cider-api's `router.rs`, restated: the
        // router keeps it private, so the two have no compile-time link.
        let api_request_timeout = Duration::from_secs(30);
        assert!(
            JELLYFIN_PROBE_DEADLINE < api_request_timeout,
            "{JELLYFIN_PROBE_DEADLINE:?} must stay under {api_request_timeout:?}",
        );
    }

    // Real clock: a paused one would skip ahead through the stall. The identity
    // request stalls 2 s against a 50 ms deadline, and the Test must read as
    // unreachable well inside 1 s.
    #[tokio::test]
    async fn jellyfin_probe_against_a_stalled_server_reports_unreachable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/System/Info/Public"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
            .mount(&server)
            .await;
        let rig = rig("http://127.0.0.1:1");
        let probe = rig
            .probe
            .with_jellyfin_probe_deadline(Duration::from_millis(50));

        let started = Instant::now();
        let err = probe
            .probe_jellyfin(&jellyfin_settings(&server.uri(), Some(JELLYFIN_API_KEY)))
            .await
            .expect_err("the stalled probe fails");
        let elapsed = started.elapsed();

        assert_eq!(UNREACHABLE, err.message());
        assert!(
            elapsed < Duration::from_secs(1),
            "the probe gave up at its deadline, not the server's: {elapsed:?}"
        );
    }

    // What Plex's and Jellyfin's Test say of the guard's refusal of `url`. A
    // docker service name is refused only at dial, which no test can make
    // happen through the probe, so the mappers are called directly.
    fn mapped(policy: &EgressPolicy, url: &str) -> [(bool, String); 2] {
        let refused = |label| {
            EgressGuard::for_policy(policy.clone(), label)
                .literal_refusal(&url.parse().expect("a test URL parses"))
                .expect("the guard refuses the address")
        };
        [
            map_plex_probe(PlexError::EgressRefused {
                source: refused(PLEX_URL_LABEL),
            }),
            map_jellyfin_probe(JellyfinError::EgressRefused {
                source: refused(JELLYFIN_URL_LABEL),
            }),
        ]
        .map(|err| (err.is_local_network(), err.message().to_owned()))
    }

    #[test]
    fn a_media_server_s_refusal_is_the_local_network_s_only_where_the_switch_lifts_it() {
        for (url, allow_private, expected) in [
            ("http://10.0.0.5:8096", false, true),
            ("http://127.0.0.1:8096", false, true),
            ("http://[::ffff:192.168.1.20]:8096", false, true),
            ("http://169.254.169.254", false, false),
            ("http://169.254.169.254", true, false),
            ("http://[::ffff:169.254.169.254]", true, false),
            ("http://[fe80::1]:8096", true, false),
            ("http://0.0.0.0:8096", false, false),
        ] {
            let said = |label| {
                let reason = egress_block_reason(url, allow_private, label);
                (expected, reason.expect("the address is refused"))
            };
            assert_eq!(
                [said(PLEX_URL_LABEL), said(JELLYFIN_URL_LABEL)],
                mapped(&EgressPolicy::new(allow_private), url),
                "{url}, switch on: {allow_private}",
            );
        }
    }

    #[tokio::test]
    async fn the_redirect_sentence_mentions_https() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/System/Info/Public"))
            .respond_with(ResponseTemplate::new(301).insert_header("Location", "https://host/"))
            .mount(&server)
            .await;
        let detail = jellyfin_probe_detail(&server, JELLYFIN_API_KEY).await;
        assert!(
            detail.contains("or use https:// if the server redirects there"),
            "the sentence must suggest https://: {detail}"
        );
    }
}
