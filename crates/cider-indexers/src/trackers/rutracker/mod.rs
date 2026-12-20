mod parse;
mod sign_in;

use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use cider_core::IndexerCategory;
use cider_http::client::RedirectPolicy;
use cider_http::error::{self, HttpError};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::DEFAULT_POLICY;
use cider_http::throttled::Runner;
use regex::Regex;
use reqwest::{Client, Response};
use tokio::sync::RwLock;
use url::Url;

use crate::error::IndexerError;
use crate::indexer::{Grabbable, Indexer, IndexerId, SearchAnswer};
use crate::request::SearchRequest;
use crate::session::Session;
use crate::trackers::grab::is_login_wall;
use crate::trackers::{self, Page, TrackerConfig};

use self::parse::TitleNormalizer;
use self::sign_in::SignIn;

const PATH_SEARCH: &str = "forum/tracker.php";
const PARAM_NM: &str = "nm";
const HEALTH_QUERY: &str = "linux";
// Operator-facing message when the provisioned cookie has expired (captcha-gated cookie path; no automatic re-login).
const REPROVISION_MESSAGE: &str =
    "RuTracker session expired — re-provision the bb_session cookie in indexer settings";
const RELOGIN_FAILED_MESSAGE: &str =
    "RuTracker still logged out after re-login — check the indexer username and password";
const KEYWORD_WILDCARD_PATTERN: &str = r"[^a-zA-Zа-яА-ЯёЁ0-9]+";
const KEYWORD_WILDCARD: &str = "%";

// Two requests per three-second window, tighter than the other adapters'
// buckets: RuTracker bans aggressive scraping.
const RATE_LIMIT: BucketConfig = BucketConfig {
    capacity: match NonZeroU32::new(2) {
        Some(cap) => cap,
        None => unreachable!(),
    },
    refill_period: Duration::from_secs(3),
};

/// A configured RuTracker indexer instance.
pub struct RutrackerIndexer {
    config: TrackerConfig,
    client: Client,
    grab_client: Client,
    login_client: Client,
    runner: Runner,
    sign_in: SignIn,
    session: RwLock<Option<Session>>,
    normalizer: TitleNormalizer,
    keyword_wildcard: Regex,
}

impl RutrackerIndexer {
    /// # Errors
    /// Returns [`IndexerError::Other`] if an HTTP client or a
    /// title-normalisation pattern fails to initialise.
    pub fn create(config: TrackerConfig) -> Result<Self, IndexerError> {
        Self::assemble(config, PerHostBucket::new(RATE_LIMIT))
    }

    fn assemble(config: TrackerConfig, rate_limiter: PerHostBucket) -> Result<Self, IndexerError> {
        // Both clients apply the session cookie as an explicit header, which
        // reqwest replays across redirects; `SameOriginOnly` stops a malicious
        // tracker from 302-ing to a foreign host to capture the cookie.
        let client = trackers::client(
            RedirectPolicy::SameOriginOnly,
            config.timeout,
            config.egress.clone(),
        )?;
        let grab_client = trackers::client(
            RedirectPolicy::SameOriginOnly,
            config.timeout,
            config.egress.clone(),
        )?;
        // The login client must NOT follow redirects: RuTracker's login POST
        // 302s with the session cookie ON the redirect response and an empty
        // body. Following the 302 to index.php would read index.php's cookies
        // (no session) and lose the auth cookie, so login is given its own
        // no-redirect client while search/grab keep the same-origin clients.
        let login_client =
            trackers::client(RedirectPolicy::None, config.timeout, config.egress.clone())?;
        let sign_in = SignIn::new(&config.auth);
        let normalizer = TitleNormalizer::create().map_err(|err| IndexerError::Other {
            source: Box::new(err),
        })?;
        let keyword_wildcard =
            Regex::new(KEYWORD_WILDCARD_PATTERN).map_err(|err| IndexerError::Other {
                source: Box::new(err),
            })?;
        let session = RwLock::new(config.session.clone());
        Ok(Self {
            config,
            client,
            grab_client,
            login_client,
            runner: Runner::new(rate_limiter, DEFAULT_POLICY),
            sign_in,
            session,
            normalizer,
            keyword_wildcard,
        })
    }

    fn search_url(&self, query: &str) -> Result<Url, IndexerError> {
        let mut url = trackers::endpoint(&self.config.base_url, PATH_SEARCH)?;
        let term = self
            .keyword_wildcard
            .replace_all(query, KEYWORD_WILDCARD)
            .into_owned();
        url.query_pairs_mut().append_pair(PARAM_NM, &term);
        Ok(url)
    }

    async fn ensure_session(&self) -> Result<Session, IndexerError> {
        if let Some(session) = self.session.read().await.as_ref() {
            return Ok(session.clone());
        }
        let resolved = self
            .sign_in
            .session(
                &self.login_client,
                &self.runner,
                trackers::rate_limit_key(&self.config.base_url, &self.config.name),
                &self.config.base_url,
            )
            .await?;
        *self.session.write().await = Some(resolved.clone());
        Ok(resolved)
    }

    async fn clear_session(&self) {
        *self.session.write().await = None;
    }

    // A walled answer under a password clears the cached session, signs in
    // again and fetches exactly once more; a still-walled retry is terminal,
    // so a rejected credential never loops. A cookie or no credential asks the
    // operator to re-provision instead.
    async fn with_session<T, F, Fut>(
        &self,
        fetch: F,
        walled: fn(&T) -> bool,
    ) -> Result<T, IndexerError>
    where
        F: Fn(Session) -> Fut + Sync,
        Fut: Future<Output = Result<T, IndexerError>> + Send,
        T: Send,
    {
        let answer = fetch(self.ensure_session().await?).await?;
        match (walled(&answer), self.sign_in.relogs_in()) {
            (false, _) => Ok(answer),
            (true, false) => Err(IndexerError::AuthFailed {
                reason: REPROVISION_MESSAGE.to_owned(),
            }),
            (true, true) => {
                self.clear_session().await;
                let retried = fetch(self.ensure_session().await?).await?;
                if walled(&retried) {
                    Err(IndexerError::AuthFailed {
                        reason: RELOGIN_FAILED_MESSAGE.to_owned(),
                    })
                } else {
                    Ok(retried)
                }
            }
        }
    }

    async fn run_get<T, R, Fut>(
        &self,
        client: &Client,
        url: &Url,
        session: &Session,
        read: R,
    ) -> Result<T, IndexerError>
    where
        R: Fn(Response) -> Fut + Sync,
        Fut: Future<Output = Result<T, HttpError>> + Send,
        T: Send,
    {
        self.runner
            .run(
                trackers::rate_limit_key(&self.config.base_url, &self.config.name),
                || async {
                    let response = error::send_ok(session.apply(client.get(url.clone()))).await?;
                    read(response).await
                },
            )
            .await
            .map_err(IndexerError::from)
    }

    async fn authed_get(&self, url: &Url) -> Result<Page, IndexerError> {
        self.with_session(
            |session| async move {
                self.run_get(&self.client, url, &session, |response| {
                    Page::read(response, decode_cp1251)
                })
                .await
            },
            |page: &Page| parse::is_logged_out(&page.body),
        )
        .await
    }

    // The `.torrent` is binary, so it is returned verbatim, never decoded.
    async fn grab_bytes(&self, url: &Url) -> Result<Bytes, IndexerError> {
        // The session cookie goes only to the tracker's own origin: a link
        // another indexer served, or a reply forged, is refused unfetched.
        if url.origin() != self.config.base_url.origin() {
            return Err(IndexerError::ForeignGrabLink);
        }
        self.with_session(
            |session| async move {
                self.run_get(&self.grab_client, url, &session, |response| async move {
                    error::read_body_capped(response).await.map(Bytes::from)
                })
                .await
            },
            |bytes: &Bytes| is_login_wall(bytes, parse::is_logged_out),
        )
        .await
    }
}

fn decode_cp1251(bytes: &[u8]) -> String {
    encoding_rs::WINDOWS_1251.decode(bytes).0.into_owned()
}

#[async_trait]
impl Indexer for RutrackerIndexer {
    fn id(&self) -> IndexerId {
        self.config.id
    }

    fn name(&self) -> &str {
        self.config.name.as_str()
    }

    fn supported_categories(&self) -> &BTreeSet<IndexerCategory> {
        &self.config.categories
    }

    fn request_timeout(&self) -> Option<Duration> {
        self.config.timeout
    }

    async fn search(&self, request: SearchRequest) -> Result<SearchAnswer, IndexerError> {
        let url = self.search_url(&request.query)?;
        let page = self.authed_get(&url).await?;
        parse::releases(&page.body, &self.config.base_url, &self.normalizer)
            .map(|releases| page.answer(releases))
            .map_err(IndexerError::from)
    }

    async fn health(&self) -> Result<(), IndexerError> {
        let url = self.search_url(HEALTH_QUERY)?;
        let page = self.authed_get(&url).await?;
        match parse::releases(&page.body, &self.config.base_url, &self.normalizer) {
            Ok(releases) if releases.is_empty() => Err(IndexerError::Other {
                source: "rutracker returned no rows for the health query".into(),
            }),
            Ok(_) => Ok(()),
            Err(failure) => Err(IndexerError::Other {
                source: failure.detail.into(),
            }),
        }
    }
}

#[async_trait]
impl Grabbable for RutrackerIndexer {
    async fn grab(&self, download_url: &Url) -> Result<Bytes, IndexerError> {
        self.grab_bytes(download_url).await
    }

    async fn current_session(&self) -> Option<Session> {
        self.session.read().await.clone()
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;
    use std::time::Duration;

    use cider_core::{
        ApiKeyCredential, CaptchaCookieCredential, FormLoginCredential, IndexerAuth,
        IndexerCategory, SessionCookieCredential, TrackerKind,
    };
    use cider_http::test_util;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, ResponseTemplate};

    use super::{PATH_SEARCH, RutrackerIndexer, decode_cp1251};
    use crate::error::IndexerError;
    use crate::indexer::{Grabbable, Indexer, IndexerId};
    use crate::request::SearchRequest;
    use crate::trackers::test_support::{CLIENT_HEADERS, MockTracker, fixture_bytes, received};
    use crate::trackers::{TrackerConfig, build};

    const SEARCH_PATH: &str = "/forum/tracker.php";
    const DOWNLOAD_PATH: &str = "/forum/dl.php";
    const LOGIN_PATH: &str = "/forum/login.php";
    // The search/grab mocks below assert it is sent verbatim.
    const LOGIN_COOKIE: &str = "bb_session=fresh; bb_ssl=1";

    // A bencoded `.torrent` with high bytes in `pieces` — proves a grab returns the file verbatim, never windows-1251-decoded.
    const TORRENT_BYTES: &[u8] =
        b"d8:announce20:http://tracker/annce4:infod6:lengthi5e4:name1:x12:piece lengthi16384e6:pieces20:\xaa\xbb\xcc\xdd\xee\xff\x00\x11\x22\x33\x44\x55\x66\x77\x88\x99\x01\x02\x03\x04ee";

    const CLOUDFLARE_CHALLENGE_PAGE: &str = "<!DOCTYPE html><html lang=\"en-US\"><head>\
        <title>Just a moment...</title></head><body><script \
        src=\"/cdn-cgi/challenge-platform/h/g/orchestrate/chl_page/v1?ray=0\"></script>\
        </body></html>";

    const CAPTCHA_LOGIN_PAGE: &str = "<form action=\"login.php\" method=\"post\">\
        <input name=\"login_username\"><input type=\"password\" name=\"login_password\">\
        <img src=\"https://static.rutracker.cc/captcha/0/abc.jpg\">\
        <input type=\"hidden\" name=\"cap_sid\" value=\"sid\"><input name=\"cap_code_0123\">\
        </form>";

    fn cloudflare_challenge() -> ResponseTemplate {
        ResponseTemplate::new(403)
            .append_header("cf-mitigated", "challenge")
            .append_header("server", "cloudflare")
            .set_body_string(CLOUDFLARE_CHALLENGE_PAGE)
    }

    fn auth_failed_reason(err: IndexerError) -> String {
        match err {
            IndexerError::AuthFailed { reason } => reason,
            other => panic!("expected AuthFailed, got {other:?}"),
        }
    }

    fn challenged_status(err: IndexerError) -> u16 {
        match err {
            IndexerError::Challenged { status } => status.as_u16(),
            other => panic!("expected Challenged, got {other:?}"),
        }
    }

    fn config_with(tracker: &MockTracker, auth: IndexerAuth) -> TrackerConfig {
        let mut config = TrackerConfig::new(
            IndexerId::new(1),
            "RuTracker".to_owned(),
            tracker.base_url("/"),
            test_util::open_egress(),
        );
        config.auth = auth;
        config.categories = BTreeSet::new();
        config
    }

    fn captcha_cookie_auth() -> IndexerAuth {
        IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new("bb_session=abc".to_owned()))
    }

    fn form_login_auth() -> IndexerAuth {
        IndexerAuth::FormLogin(FormLoginCredential::new(
            "alice".to_owned(),
            "hunter2".to_owned(),
        ))
    }

    // `times` is the expected hit count — the relogin tests assert it is bounded.
    async fn mount_login(tracker: &MockTracker, times: u64) {
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .and(body_string_contains("login_username=alice"))
            .and(body_string_contains("login_password=hunter2"))
            // `вход` UTF-8 percent-encoded — proves the submit field is sent.
            .and(body_string_contains("login=%D0%B2%D1%85%D0%BE%D0%B4"))
            .respond_with(
                ResponseTemplate::new(302)
                    .append_header("location", "/forum/index.php")
                    .append_header("set-cookie", "bb_session=fresh; Path=/; HttpOnly")
                    .append_header("set-cookie", "bb_ssl=1; Path=/"),
            )
            .expect(times)
            .mount(tracker.server())
            .await;
    }

    fn indexer_for(tracker: &MockTracker) -> RutrackerIndexer {
        RutrackerIndexer::create(config_with(tracker, captcha_cookie_auth()))
            .expect("adapter builds")
    }

    fn request() -> SearchRequest {
        SearchRequest {
            query: "dune part two".to_owned(),
            categories: BTreeSet::new(),
            limit: None,
            tv: None,
        }
    }

    #[tokio::test]
    async fn search_parses_rows_and_strips_russian_titles() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(2, releases.len());
        let movie = &releases[0];
        assert_eq!("Dune: Part Two (2024) BDRemux 2160p", movie.title);
        assert_eq!(64_424_509_440, movie.size_bytes);
        assert_eq!(Some(123), movie.seeders);
        assert!(movie.categories.contains(&IndexerCategory::MoviesHD));
        assert!(
            movie.download_url.as_str().contains("/forum/dl.php?t="),
            "download resolved against the tracker base: {}",
            movie.download_url
        );
        let series = &releases[1];
        assert!(
            series.title.contains("S4E1-9 of 9"),
            "got: {}",
            series.title
        );
        assert_eq!(Some(0), series.seeders);
    }

    #[tokio::test]
    async fn search_surfaces_animated_series_with_parseable_seasons() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "animated_series.cp1251.html"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(3, releases.len());
        // Every animated-series forum (Мультсериалы HD/UHD/DVD Video) routes
        // to a TV bucket so a TV search reaches them.
        for release in &releases {
            assert!(
                release
                    .categories
                    .iter()
                    .any(|category| (5000..6000).contains(&category.newznab_code())),
                "animated series must be a TV release: {} {:?}",
                release.title,
                release.categories
            );
        }
        let s1 = &releases[0];
        assert!(s1.title.contains("X-Men '97"), "got: {}", s1.title);
        assert!(
            s1.title.contains("S1E1-10 of 10"),
            "S1 season pack not normalised to a parseable range: {}",
            s1.title
        );
        assert!(s1.categories.contains(&IndexerCategory::TVHD));
        let s2 = &releases[1];
        assert!(
            s2.title.contains("S2E1-2 of 9"),
            "S2 partial pack not normalised: {}",
            s2.title
        );
        assert!(s2.categories.contains(&IndexerCategory::TVUHD));
        // Forum 816 (DVD Video) is mapped to TV HD.
        assert!(releases[2].categories.contains(&IndexerCategory::TVHD));
    }

    #[tokio::test]
    async fn empty_results_page_yields_no_releases() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(SEARCH_PATH, fixture_bytes("rutracker", "empty.cp1251.html"))
            .await;
        let indexer = indexer_for(&tracker);
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert!(releases.is_empty());
    }

    #[tokio::test]
    async fn expired_cookie_maps_to_auth_failed() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("a logged-out page must surface as auth failure");
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth_failed() {
        let tracker = MockTracker::start().await;
        tracker.mount_status(SEARCH_PATH, 403).await;
        let indexer = indexer_for(&tracker);
        let err = indexer.search(request()).await.expect_err("403 must error");
        assert!(matches!(err, IndexerError::AuthFailed { .. }));
    }

    #[tokio::test]
    async fn server_error_maps_to_unreachable() {
        let tracker = MockTracker::start().await;
        tracker.mount_status(SEARCH_PATH, 500).await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("persistent 500 must error");
        assert!(matches!(err, IndexerError::Unreachable { .. }));
    }

    #[tokio::test]
    async fn health_healthy_when_rows_present() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        indexer.health().await.expect("rows present is healthy");
    }

    #[tokio::test]
    async fn health_degraded_when_no_rows() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(SEARCH_PATH, fixture_bytes("rutracker", "empty.cp1251.html"))
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .health()
            .await
            .expect_err("zero rows on a common term is degraded");
        assert!(matches!(err, IndexerError::Other { .. }));
    }

    #[test]
    fn cp1251_round_trips_cyrillic() {
        let decoded = decode_cp1251(&fixture_bytes("rutracker", "search.cp1251.html"));
        assert!(
            decoded.contains("Дюна"),
            "windows-1251 Cyrillic did not decode"
        );
        assert!(
            !decoded.contains('\u{fffd}'),
            "decode produced replacement chars"
        );
    }

    #[test]
    fn search_path_is_the_forum_tracker_endpoint() {
        assert_eq!("forum/tracker.php", PATH_SEARCH);
    }

    #[tokio::test]
    async fn grab_sends_session_cookie_and_returns_torrent_bytes() {
        let tracker = MockTracker::start().await;
        // Only answers when the operator-provisioned bb_session cookie is sent.
        tracker
            .mount_get_bytes_with_cookie(DOWNLOAD_PATH, "bb_session=abc", TORRENT_BYTES.to_vec())
            .await;
        let indexer = indexer_for(&tracker);
        let bytes = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect("grab returns the torrent");
        assert_eq!(TORRENT_BYTES, bytes.as_ref());
    }

    #[tokio::test]
    async fn grab_refuses_a_link_off_the_trackers_own_origin() {
        let tracker = MockTracker::start().await;
        let elsewhere = MockTracker::start().await;
        elsewhere
            .mount_get_bytes(DOWNLOAD_PATH, TORRENT_BYTES.to_vec())
            .await;
        let indexer = indexer_for(&tracker);

        let err = indexer
            .grab(&elsewhere.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("a link on another origin is refused");

        assert!(matches!(err, IndexerError::ForeignGrabLink), "got {err:?}");
        let fetched = elsewhere
            .server()
            .received_requests()
            .await
            .expect("request recording");
        assert!(
            fetched.is_empty(),
            "the other origin was dialled: {fetched:?}"
        );
    }

    #[tokio::test]
    async fn grab_does_not_decode_cp1251() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(DOWNLOAD_PATH, TORRENT_BYTES.to_vec())
            .await;
        let indexer = indexer_for(&tracker);
        let bytes = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect("grab");
        assert_eq!(TORRENT_BYTES.len(), bytes.len());
        assert_eq!(TORRENT_BYTES, bytes.as_ref());
    }

    #[tokio::test]
    async fn grab_logged_out_is_auth_failed() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                DOWNLOAD_PATH,
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("a logged-out page must surface as auth failure");
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn grab_oversize_body_is_rejected() {
        const OVER_CAP_BYTES: usize = 16 * 1024 * 1024 + 1;
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(DOWNLOAD_PATH, vec![0_u8; OVER_CAP_BYTES])
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("an oversize body must be rejected");
        assert!(
            matches!(err, IndexerError::Unreachable { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn form_login_obtains_session_then_search_succeeds() {
        let tracker = MockTracker::start().await;
        mount_login(&tracker, 1).await;
        // The search GET only answers when the login-issued cookie is replayed,
        // proving the form-login session feeds search.
        tracker
            .mount_get_bytes_with_cookie(
                SEARCH_PATH,
                LOGIN_COOKIE,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let releases = indexer
            .search(request())
            .await
            .expect("search succeeds")
            .releases;
        assert_eq!(2, releases.len());
        assert_eq!("Dune: Part Two (2024) BDRemux 2160p", releases[0].title);
    }

    #[tokio::test]
    async fn form_login_rejected_status_is_auth_failed() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(403).set_body_string("nope"))
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("a rejected login must fail");
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn form_login_captcha_challenge_suggests_cookie_fallback() {
        let tracker = MockTracker::start().await;
        // 200 OK login form with NO session cookie and the captcha fields:
        // RuTracker captcha-gated the login.
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string(CAPTCHA_LOGIN_PAGE))
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let reason = auth_failed_reason(
            indexer
                .search(request())
                .await
                .expect_err("a captcha-gated login must fail"),
        );
        assert!(
            reason.contains("captcha") && reason.contains("cookie"),
            "reason must point at the captcha-cookie fallback: {reason}"
        );
    }

    #[tokio::test]
    async fn a_challenged_form_login_is_challenged_not_a_refused_login() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(cloudflare_challenge())
            .expect(1)
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("a challenged login must fail");
        assert!(
            !err.to_string().contains("Just a moment"),
            "the error carries none of the challenge page, got: {err}"
        );
        assert_eq!(
            403,
            challenged_status(err),
            "a challenged 403 is Challenged with its status"
        );
    }

    #[tokio::test]
    async fn form_login_without_captcha_or_challenge_asks_to_check_credentials() {
        let tracker = MockTracker::start().await;
        // The plain login form again, echoing the submitted form: a rejected
        // username or password.
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(|req: &wiremock::Request| {
                ResponseTemplate::new(200).set_body_bytes(req.body.clone())
            })
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let reason = auth_failed_reason(
            indexer
                .search(request())
                .await
                .expect_err("a rejected login must fail"),
        );
        assert!(reason.contains("username and password"), "got: {reason}");
        assert!(
            !reason.contains("captcha"),
            "no captcha was served: {reason}"
        );
        assert!(!reason.contains("hunter2"), "password echoed: {reason}");
    }

    #[tokio::test]
    async fn a_search_a_challenge_answers_is_challenged() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(cloudflare_challenge())
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("a challenged search must fail");
        assert!(
            !err.to_string().contains("Just a moment"),
            "the error carries none of the challenge page, got: {err}"
        );
        assert_eq!(
            403,
            challenged_status(err),
            "a challenged 403 is Challenged with its status"
        );
    }

    #[tokio::test]
    async fn a_search_a_challenge_page_answers_without_its_header_is_challenged() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(ResponseTemplate::new(403).set_body_string(CLOUDFLARE_CHALLENGE_PAGE))
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("a challenged search must fail");
        assert_eq!(
            403,
            challenged_status(err),
            "a challenged 403 is Challenged with its status"
        );
    }

    #[tokio::test]
    async fn a_challenged_503_search_is_answered_once_not_retried() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(
                ResponseTemplate::new(503)
                    .append_header("cf-mitigated", "challenge")
                    .set_body_string(CLOUDFLARE_CHALLENGE_PAGE),
            )
            .expect(1)
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("a challenged search must fail");
        assert_eq!(
            503,
            challenged_status(err),
            "a challenged 503 is Challenged with its status"
        );
    }

    #[tokio::test]
    async fn a_grab_a_challenge_answers_is_challenged() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(DOWNLOAD_PATH))
            .respond_with(cloudflare_challenge())
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("a challenged grab must fail");
        assert_eq!(
            403,
            challenged_status(err),
            "a challenged 403 is Challenged with its status"
        );
    }

    #[tokio::test]
    async fn search_relogins_once_on_expired_session_then_succeeds() {
        let tracker = MockTracker::start().await;
        // The seeded session is stale: the first search GET lands logged out;
        // every later GET (after the relogin) returns real rows.
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(fixture_bytes("rutracker", "logged_out.cp1251.html")),
            )
            .up_to_n_times(1)
            .mount(tracker.server())
            .await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        mount_login(&tracker, 1).await;
        let mut config = config_with(&tracker, form_login_auth());
        config.session = Some(crate::session::Session::new(
            "bb_session=stale".to_owned(),
            None,
        ));
        let indexer = RutrackerIndexer::create(config).expect("adapter builds");
        let releases = indexer
            .search(request())
            .await
            .expect("relogin retry succeeds")
            .releases;
        assert_eq!(2, releases.len());
    }

    #[tokio::test]
    async fn search_relogin_still_logged_out_is_auth_failed_without_looping() {
        let tracker = MockTracker::start().await;
        // The search GET is logged out forever; the login POST is expected at
        // most twice (initial + exactly one relogin) — a loop would exceed it
        // and fail the mock's verified count on drop.
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        mount_login(&tracker, 2).await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("persistent logged-out must fail");
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn grab_with_form_login_session_returns_torrent_bytes() {
        let tracker = MockTracker::start().await;
        mount_login(&tracker, 1).await;
        // dl.php only answers with the login-issued cookie, proving the
        // form-login session feeds the grab unchanged.
        tracker
            .mount_get_bytes_with_cookie(DOWNLOAD_PATH, LOGIN_COOKIE, TORRENT_BYTES.to_vec())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let bytes = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect("grab returns the torrent");
        assert_eq!(TORRENT_BYTES, bytes.as_ref());
    }

    #[tokio::test]
    async fn grab_relogins_once_on_login_wall_then_succeeds() {
        let tracker = MockTracker::start().await;
        // The seeded session is stale: the first grab lands on the login wall;
        // the single relogin retry then gets the file.
        Mock::given(method("GET"))
            .and(path(DOWNLOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(fixture_bytes("rutracker", "logged_out.cp1251.html")),
            )
            .up_to_n_times(1)
            .mount(tracker.server())
            .await;
        tracker
            .mount_get_bytes(DOWNLOAD_PATH, TORRENT_BYTES.to_vec())
            .await;
        mount_login(&tracker, 1).await;
        let mut config = config_with(&tracker, form_login_auth());
        config.session = Some(crate::session::Session::new(
            "bb_session=stale".to_owned(),
            None,
        ));
        let indexer = RutrackerIndexer::create(config).expect("adapter builds");
        let bytes = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect("relogin retry returns the torrent");
        assert_eq!(TORRENT_BYTES, bytes.as_ref());
    }

    #[tokio::test]
    async fn grab_relogin_still_logged_out_is_auth_failed_without_looping() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                DOWNLOAD_PATH,
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        mount_login(&tracker, 2).await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("persistent login wall must fail");
        assert!(
            matches!(err, IndexerError::AuthFailed { .. }),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn build_succeeds_for_form_login_config() {
        let tracker = MockTracker::start().await;
        build(
            TrackerKind::Rutracker,
            config_with(&tracker, form_login_auth()),
        )
        .expect("a form-login config now builds a live indexer");
    }

    #[tokio::test]
    async fn captcha_cookie_logged_out_does_not_relogin() {
        let tracker = MockTracker::start().await;
        // A logged-out GET under the captcha-cookie auth must surface the
        // re-provision error directly, with no login POST attempted. The login
        // mock expects zero hits; any relogin would fail its count on drop.
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(tracker.server())
            .await;
        let indexer = indexer_for(&tracker);
        let err = indexer
            .search(request())
            .await
            .expect_err("captcha cookie logged out must fail");
        match err {
            IndexerError::AuthFailed { reason } => {
                assert!(
                    reason.contains("re-provision"),
                    "captcha cookie must ask to re-provision, not relogin: {reason}"
                );
            }
            other => panic!("expected AuthFailed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_cookie_replays_the_cookie_and_asks_to_reprovision_on_a_wall() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes_with_cookie(
                SEARCH_PATH,
                "bb_session=pasted",
                fixture_bytes("rutracker", "logged_out.cp1251.html"),
            )
            .await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(tracker.server())
            .await;
        let auth = IndexerAuth::SessionCookie(SessionCookieCredential::new(
            "bb_session=pasted".to_owned(),
        ));
        let indexer =
            RutrackerIndexer::create(config_with(&tracker, auth)).expect("adapter builds");
        let reason = auth_failed_reason(
            indexer
                .search(request())
                .await
                .expect_err("a logged-out page under a pasted cookie must fail"),
        );
        assert!(
            reason.contains("re-provision"),
            "a pasted cookie asks to re-provision, never logs in: {reason}"
        );
    }

    #[tokio::test]
    async fn none_and_api_key_send_no_cookie_and_ask_to_reprovision_on_a_wall() {
        for auth in [
            IndexerAuth::None,
            IndexerAuth::ApiKey(ApiKeyCredential::new("key".to_owned())),
        ] {
            let tracker = MockTracker::start().await;
            tracker
                .mount_get_bytes(
                    SEARCH_PATH,
                    fixture_bytes("rutracker", "logged_out.cp1251.html"),
                )
                .await;
            Mock::given(method("POST"))
                .and(path(LOGIN_PATH))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(tracker.server())
                .await;
            let indexer =
                RutrackerIndexer::create(config_with(&tracker, auth)).expect("adapter builds");
            let reason = auth_failed_reason(
                indexer
                    .search(request())
                    .await
                    .expect_err("a logged-out page with no credential must fail"),
            );
            assert!(
                reason.contains("re-provision"),
                "no credential must ask to re-provision the cookie: {reason}"
            );
            let requests = tracker
                .server()
                .received_requests()
                .await
                .expect("request recording is on");
            assert!(
                requests
                    .iter()
                    .all(|request| !request.headers.contains_key("cookie")),
                "no credential sends no Cookie header"
            );
        }
    }

    #[tokio::test]
    async fn a_login_server_error_is_retried_then_signs_in() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .expect(1)
            .mount(tracker.server())
            .await;
        mount_login(&tracker, 1).await;
        tracker
            .mount_get_bytes_with_cookie(
                SEARCH_PATH,
                LOGIN_COOKIE,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let releases = indexer
            .search(request())
            .await
            .expect("the retried login signs in and the search succeeds")
            .releases;
        assert_eq!(
            2,
            releases.len(),
            "the retried login yields both fixture rows"
        );
    }

    #[tokio::test]
    async fn a_retried_login_and_the_search_take_a_token_each_from_one_bucket() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .expect(1)
            .mount(tracker.server())
            .await;
        mount_login(&tracker, 1).await;
        tracker
            .mount_get_bytes_with_cookie(
                SEARCH_PATH,
                LOGIN_COOKIE,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let bucket = test_util::unrefilled_bucket(
            NonZeroU32::new(3).expect("a bucket holds at least one token"),
        );
        let base_url = tracker.base_url("/");

        RutrackerIndexer::assemble(config_with(&tracker, form_login_auth()), bucket.clone())
            .expect("adapter builds")
            .search(request())
            .await
            .expect("the retried login signs in and the search succeeds");

        assert!(
            !test_util::has_a_token_left(&bucket, base_url.host_str().expect("host")).await,
            "the login, its retry and the search each took one of the tracker's three tokens"
        );
    }

    #[tokio::test]
    async fn a_login_error_never_carries_the_echoed_password() {
        for (status, cf) in [(500, false), (429, false), (503, true)] {
            let tracker = MockTracker::start().await;
            Mock::given(method("POST"))
                .and(path(LOGIN_PATH))
                .respond_with(move |req: &wiremock::Request| {
                    let echo = ResponseTemplate::new(status).set_body_bytes(req.body.clone());
                    if cf {
                        echo.append_header("cf-mitigated", "challenge")
                    } else {
                        echo
                    }
                })
                .mount(tracker.server())
                .await;
            let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
                .expect("adapter builds");
            let err = indexer
                .search(request())
                .await
                .expect_err("an echoed login form signs nobody in");
            let rendered = format!("{err} {err:?}");
            assert!(
                !rendered.contains("hunter2"),
                "status {status}: the error must not carry the password: {rendered}"
            );
        }
    }

    #[tokio::test]
    async fn a_challenged_login_server_error_is_challenged_and_not_retried() {
        for headers in [&[("cf-mitigated", "challenge")][..], &[]] {
            let tracker = MockTracker::start().await;
            let mut answer = ResponseTemplate::new(503).set_body_string(CLOUDFLARE_CHALLENGE_PAGE);
            for (name, value) in headers {
                answer = answer.append_header(*name, *value);
            }
            Mock::given(method("POST"))
                .and(path(LOGIN_PATH))
                .respond_with(answer)
                .expect(1)
                .mount(tracker.server())
                .await;
            let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
                .expect("adapter builds");
            let err = indexer
                .search(request())
                .await
                .expect_err("a challenged login must fail");
            assert_eq!(
                503,
                challenged_status(err),
                "a challenged 503 login is Challenged, headers {headers:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_login_429_carrying_challenge_markers_stays_a_rate_limit() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(
                ResponseTemplate::new(429)
                    .append_header("cf-mitigated", "challenge")
                    .set_body_string(CLOUDFLARE_CHALLENGE_PAGE),
            )
            .expect(1)
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("a rate-limited login must fail");
        assert!(
            matches!(err, IndexerError::RateLimited { .. }),
            "a login 429 stays a rate limit whatever markers it carries, got {err:?}"
        );
    }

    #[tokio::test]
    async fn a_rate_limited_login_carries_its_retry_after() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120"))
            .expect(1)
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("a rate-limited login must fail");
        assert!(
            matches!(err, IndexerError::RateLimited { retry_after: Some(wait) } if wait == Duration::from_mins(2)),
            "the login 429's Retry-After rides RateLimited, got {err:?}"
        );
    }

    #[tokio::test]
    async fn a_login_redirect_without_the_session_cookie_is_auth_failed() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(
                ResponseTemplate::new(302)
                    .append_header("location", "/forum/index.php")
                    .append_header("set-cookie", "bb_ssl=1; Path=/"),
            )
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let reason = auth_failed_reason(
            indexer
                .search(request())
                .await
                .expect_err("a login that sets no bb_session must fail"),
        );
        assert!(
            reason.contains("username and password"),
            "a login without bb_session must ask to check the credential: {reason}"
        );
    }

    #[tokio::test]
    async fn a_login_cookie_whose_value_names_bb_session_is_auth_failed() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(
                ResponseTemplate::new(302)
                    .append_header("location", "/forum/index.php")
                    .append_header("set-cookie", "other=bb_session; Path=/"),
            )
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let reason = auth_failed_reason(
            indexer
                .search(request())
                .await
                .expect_err("a cookie merely valued bb_session signs nobody in"),
        );
        assert!(
            reason.contains("username and password"),
            "only a cookie named bb_session signs in: {reason}"
        );
    }

    #[tokio::test]
    async fn a_login_server_error_past_its_retries_is_unreachable() {
        let tracker = MockTracker::start().await;
        Mock::given(method("POST"))
            .and(path(LOGIN_PATH))
            .respond_with(ResponseTemplate::new(500))
            .mount(tracker.server())
            .await;
        let indexer = RutrackerIndexer::create(config_with(&tracker, form_login_auth()))
            .expect("adapter builds");
        let err = indexer
            .search(request())
            .await
            .expect_err("a login answering 500 every time must fail");
        assert!(
            matches!(err, IndexerError::Unreachable { .. }),
            "a login 5xx past its retries is Unreachable, got {err:?}"
        );
    }

    #[tokio::test]
    async fn the_search_and_the_grab_send_their_exact_requests_with_the_session_cookie() {
        let tracker = MockTracker::start().await;
        tracker
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        tracker
            .mount_get_bytes(DOWNLOAD_PATH, TORRENT_BYTES.to_vec())
            .await;
        let indexer = indexer_for(&tracker);

        indexer.search(request()).await.expect("the search answers");
        indexer
            .grab(&tracker.base_url("/forum/dl.php?t=42"))
            .await
            .expect("the grab answers");

        let headers = format!("[cookie: bb_session=abc; {CLIENT_HEADERS}]");
        assert_eq!(
            vec![
                format!("GET /forum/tracker.php?nm=dune%25part%25two {headers} "),
                format!("GET /forum/dl.php?t=42 {headers} "),
            ],
            received(tracker.server()).await,
        );
    }

    #[tokio::test]
    async fn a_search_follows_a_same_origin_redirect_and_stops_a_cross_origin_one() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/forum/moved.php"))
            .mount(tracker.server())
            .await;
        tracker
            .mount_get_bytes(
                "/forum/moved.php",
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let followed = indexer_for(&tracker)
            .search(request())
            .await
            .expect("a redirect within the tracker's origin is followed")
            .releases;
        assert_eq!(2, followed.len(), "the redirect target's rows are read");

        let elsewhere = MockTracker::start().await;
        elsewhere
            .mount_get_bytes(
                SEARCH_PATH,
                fixture_bytes("rutracker", "search.cp1251.html"),
            )
            .await;
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(SEARCH_PATH))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", elsewhere.base_url(SEARCH_PATH).as_str()),
            )
            .mount(tracker.server())
            .await;
        let err = indexer_for(&tracker)
            .search(request())
            .await
            .expect_err("a redirect to another origin is not followed");
        assert!(
            matches!(err, IndexerError::Unreachable { .. }),
            "got {err:?}"
        );
        assert!(
            received(elsewhere.server()).await.is_empty(),
            "the other origin was dialled"
        );
    }

    #[tokio::test]
    async fn a_grab_follows_a_same_origin_redirect_and_stops_a_cross_origin_one() {
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(DOWNLOAD_PATH))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "/forum/file.torrent"),
            )
            .mount(tracker.server())
            .await;
        tracker
            .mount_get_bytes("/forum/file.torrent", TORRENT_BYTES.to_vec())
            .await;
        let bytes = indexer_for(&tracker)
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect("a redirect within the tracker's origin is followed");
        assert_eq!(TORRENT_BYTES, bytes.as_ref());

        let elsewhere = MockTracker::start().await;
        elsewhere
            .mount_get_bytes(DOWNLOAD_PATH, TORRENT_BYTES.to_vec())
            .await;
        let tracker = MockTracker::start().await;
        Mock::given(method("GET"))
            .and(path(DOWNLOAD_PATH))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", elsewhere.base_url(DOWNLOAD_PATH).as_str()),
            )
            .mount(tracker.server())
            .await;
        let err = indexer_for(&tracker)
            .grab(&tracker.base_url(DOWNLOAD_PATH))
            .await
            .expect_err("a redirect to another origin is not followed");
        assert!(
            matches!(err, IndexerError::Unreachable { .. }),
            "got {err:?}"
        );
        assert!(
            received(elsewhere.server()).await.is_empty(),
            "the other origin was dialled"
        );
    }
}
