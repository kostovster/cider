//! [`LibraryNotifier`], a media server that rescans its library on request,
//! and [`refresh_all`], which asks a set of them at once, best-effort.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::redact;
use cider_core::MediaType;
use futures_util::future;
use thiserror::Error;

use crate::{JellyfinError, PlexError};

/// Upper bound on one server's refresh inside [`refresh_all`].
pub const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// A media server cider asks to rescan its library after landing media.
#[async_trait]
pub trait LibraryNotifier: Send + Sync {
    /// The server's name for logs: "Plex" or "Jellyfin".
    fn provider(&self) -> &'static str;

    /// Ask the server to rescan its library or libraries for `media`.
    ///
    /// # Errors
    /// The adapter's own error, wrapped in [`RefreshError`], when the server
    /// refused or could not be reached.
    async fn refresh(&self, media: MediaType) -> Result<RefreshOutcome, RefreshError>;
}

/// What a successful [`LibraryNotifier::refresh`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// A refresh request was sent and accepted.
    Refreshed,
    /// This server has no library for the media type: no refresh request was
    /// sent.
    Unmapped,
}

/// A failed [`LibraryNotifier::refresh`], carrying the adapter's typed error.
#[derive(Debug, Error)]
pub enum RefreshError {
    /// The Plex adapter failed.
    #[error(transparent)]
    Plex(#[from] PlexError),
    /// The Jellyfin adapter failed.
    #[error(transparent)]
    Jellyfin(#[from] JellyfinError),
}

/// Ask every notifier to rescan its library for `media`, all at once, each
/// under its own `timeout`, and wait for them all.
///
/// Best-effort and non-fatal: a failure or a timeout logs one `warn!` and
/// never delays or cancels another server's refresh. A sent refresh logs one
/// `debug!` "library refresh sent"; a server with no library for `media` sent
/// nothing and logs nothing. `site` names the caller in every line.
pub async fn refresh_all(
    notifiers: &[Arc<dyn LibraryNotifier>],
    media: MediaType,
    timeout: Duration,
    site: &'static str,
) {
    future::join_all(
        notifiers
            .iter()
            .map(|notifier| refresh_one(notifier.as_ref(), media, timeout, site)),
    )
    .await;
}

async fn refresh_one(
    notifier: &dyn LibraryNotifier,
    media: MediaType,
    timeout: Duration,
    site: &'static str,
) {
    let provider = notifier.provider();
    let media_name = media.as_str();
    match tokio::time::timeout(timeout, notifier.refresh(media)).await {
        Ok(Ok(RefreshOutcome::Refreshed)) => {
            tracing::debug!(provider, media = media_name, site, "library refresh sent");
        }
        Ok(Ok(RefreshOutcome::Unmapped)) => {}
        Ok(Err(err)) => {
            tracing::warn!(
                provider,
                media = media_name,
                site,
                error = %redact::log_excerpt(&err.to_string()),
                "library refresh failed (non-fatal)",
            );
        }
        Err(_elapsed) => {
            tracing::warn!(
                provider,
                media = media_name,
                site,
                timeout_secs = timeout.as_secs_f64(),
                "library refresh timed out (non-fatal)",
            );
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_core::MediaType;
    use cider_http::test_util;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{DEFAULT_REFRESH_TIMEOUT, LibraryNotifier, refresh_all};
    use crate::{JellyfinClient, JellyfinConfig, PlexClient, PlexConfig, PlexSections};

    const ATTEMPTS: u32 = 3;
    const SITE: &str = "notifier_test";
    const MOVIES_REFRESH: &str = "/library/sections/1/refresh";
    // A Jellyfin listing of one movies, one tvshows and one music library.
    const JELLYFIN_LISTING: &str = include_str!("../tests/fixtures/jellyfin/virtual-folders.json");
    const JELLYFIN_LISTING_PATH: &str = "/Library/VirtualFolders";
    // The movies library of [`JELLYFIN_LISTING`].
    const JELLYFIN_MOVIES_REFRESH: &str = "/Items/f137a2dd21bbc1b99aa5c0f6bf02a805/Refresh";

    #[tokio::test(start_paused = true)]
    async fn refresh_all_with_no_notifiers_returns_at_once() {
        let started = tokio::time::Instant::now();
        refresh_all(&[], MediaType::Movies, DEFAULT_REFRESH_TIMEOUT, SITE).await;
        assert_eq!(
            Duration::ZERO,
            started.elapsed(),
            "an empty slice waits on no timer",
        );
    }

    #[tokio::test]
    async fn refresh_all_with_two_notifiers_refreshes_both() {
        let first = server_answering(ResponseTemplate::new(200)).await;
        let second = server_answering(ResponseTemplate::new(200)).await;
        let notifiers = [
            plex_on(&first, movies_only()),
            plex_on(&second, movies_only()),
        ];

        refresh_all(&notifiers, MediaType::Movies, DEFAULT_REFRESH_TIMEOUT, SITE).await;

        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&first).await,
            "the first server received one refresh",
        );
        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&second).await,
            "the second server received one refresh",
        );
    }

    #[tokio::test]
    async fn a_failing_notifier_does_not_stop_the_other() {
        let failing = server_answering(ResponseTemplate::new(500)).await;
        let healthy = server_answering(ResponseTemplate::new(200)).await;
        let notifiers = [
            plex_on(&failing, movies_only()),
            plex_on(&healthy, movies_only()),
        ];

        refresh_all(&notifiers, MediaType::Movies, DEFAULT_REFRESH_TIMEOUT, SITE).await;

        assert_eq!(
            usize::try_from(ATTEMPTS).expect("attempts fit usize"),
            received_paths(&failing).await.len(),
            "the failing server answered 500 on every attempt",
        );
        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&healthy).await,
            "the healthy server still received its refresh",
        );
    }

    // Real clock by necessity: the property is a wall-time bound, and a paused clock
    // would skip ahead through the stall, which lives in the wiremock response. The
    // healthy server's refresh must also land inside the bound, so the bound is 1 s:
    // a loaded host can stretch that round trip past a few tens of milliseconds.
    #[tokio::test]
    async fn a_hung_notifier_is_bounded_and_the_other_still_refreshes() {
        const STALL: Duration = Duration::from_secs(10);
        const BOUND: Duration = Duration::from_secs(1);
        let hung = server_answering(ResponseTemplate::new(200).set_delay(STALL)).await;
        let healthy = server_answering(ResponseTemplate::new(200)).await;
        let notifiers = [
            plex_on(&hung, movies_only()),
            plex_on(&healthy, movies_only()),
        ];

        let started = Instant::now();
        refresh_all(&notifiers, MediaType::Movies, BOUND, SITE).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(2),
            "the timeout bounded the hung server ({elapsed:?}); it stalls for {STALL:?}",
        );
        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&healthy).await,
            "the healthy server still received its refresh",
        );
    }

    // Real clock by necessity, since a paused one would skip ahead through the
    // stalls: back-to-back refreshes would take at least two bounds (2 s), so
    // finishing under 1.8 s shows they ran at once. The 800 ms margin holds on a
    // loaded machine.
    #[tokio::test]
    async fn notifiers_run_concurrently_not_back_to_back() {
        const STALL: Duration = Duration::from_secs(10);
        const BOUND: Duration = Duration::from_secs(1);
        let first = server_answering(ResponseTemplate::new(200).set_delay(STALL)).await;
        let second = server_answering(ResponseTemplate::new(200).set_delay(STALL)).await;
        let notifiers = [
            plex_on(&first, movies_only()),
            plex_on(&second, movies_only()),
        ];

        let started = Instant::now();
        refresh_all(&notifiers, MediaType::Movies, BOUND, SITE).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(1_800),
            "two hung servers cost one bound, not two ({elapsed:?})",
        );
    }

    #[tokio::test]
    async fn refresh_all_refreshes_plex_and_jellyfin_together() {
        let plex = server_answering(ResponseTemplate::new(200)).await;
        let jellyfin = jellyfin_server(Duration::ZERO).await;
        let notifiers = [plex_on(&plex, movies_only()), jellyfin_on(&jellyfin)];

        refresh_all(&notifiers, MediaType::Movies, DEFAULT_REFRESH_TIMEOUT, SITE).await;

        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&plex).await,
            "Plex received one refresh of its movies section",
        );
        assert_eq!(
            vec![JELLYFIN_LISTING_PATH, JELLYFIN_MOVIES_REFRESH],
            received_paths(&jellyfin).await,
            "Jellyfin lists its libraries, then refreshes the movies one",
        );
    }

    // Real clock by necessity: the property is a wall-time bound, and a paused clock
    // would skip ahead through the stall, which lives in the wiremock response. Plex's
    // refresh must land inside the bound, so the bound is 1 s, as above.
    #[tokio::test]
    async fn a_hung_jellyfin_does_not_stop_plex_refreshing() {
        const STALL: Duration = Duration::from_secs(10);
        const BOUND: Duration = Duration::from_secs(1);
        let plex = server_answering(ResponseTemplate::new(200)).await;
        let jellyfin = jellyfin_server(STALL).await;
        let notifiers = [plex_on(&plex, movies_only()), jellyfin_on(&jellyfin)];

        let started = Instant::now();
        refresh_all(&notifiers, MediaType::Movies, BOUND, SITE).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(2),
            "the timeout bounded the hung Jellyfin ({elapsed:?}); it stalls for {STALL:?}",
        );
        assert_eq!(
            vec![MOVIES_REFRESH],
            received_paths(&plex).await,
            "Plex still received its refresh",
        );
        assert_eq!(
            vec![JELLYFIN_LISTING_PATH],
            received_paths(&jellyfin).await,
            "Jellyfin was asked and hung on its listing",
        );
    }

    #[tokio::test]
    async fn an_unmapped_media_type_sends_nothing() {
        let server = MockServer::builder().start().await;
        let notifiers = [plex_on(&server, movies_only())];

        refresh_all(&notifiers, MediaType::Tv, DEFAULT_REFRESH_TIMEOUT, SITE).await;

        let received = received_paths(&server).await;
        assert!(
            received.is_empty(),
            "a server with no series section receives nothing: {received:?}",
        );
    }

    fn movies_only() -> PlexSections {
        PlexSections {
            movies: Some("1".to_owned()),
            series: None,
            music: None,
        }
    }

    fn plex_on(server: &MockServer, sections: PlexSections) -> Arc<dyn LibraryNotifier> {
        Arc::new(
            PlexClient::create(
                PlexConfig::new(
                    BaseUrl::parse(&server.uri()).expect("server uri"),
                    SecretString::new("plex-token"),
                    sections,
                    test_util::open_egress(),
                ),
                test_util::roomy_bucket(),
                test_util::fast_retry(ATTEMPTS),
            )
            .expect("plex client builds"),
        )
    }

    fn jellyfin_on(server: &MockServer) -> Arc<dyn LibraryNotifier> {
        Arc::new(
            JellyfinClient::create(
                JellyfinConfig::new(
                    BaseUrl::parse(&server.uri()).expect("the server URI parses"),
                    SecretString::new("5f0c2a9e8b7d4c3e9a1f6b2d8e4c7a90"),
                    test_util::open_egress(),
                ),
                test_util::roomy_bucket(),
                test_util::fast_retry(ATTEMPTS),
            )
            .expect("the jellyfin client builds"),
        )
    }

    async fn jellyfin_server(listing_delay: Duration) -> MockServer {
        let server = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path(JELLYFIN_LISTING_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(JELLYFIN_LISTING, "application/json")
                    .set_delay(listing_delay),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        server
    }

    async fn received_paths(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|request| request.url.path().to_owned())
            .collect()
    }

    async fn server_answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }
}
