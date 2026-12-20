//! Per-instance tracker config and the kind → [`Indexer`] factory.

use std::collections::BTreeSet;
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_core::{IndexerAuth, IndexerCategory, TrackerKind};
use cider_http::egress::EgressGuard;
use url::Url;

use crate::adapters::{NewznabConfig, NewznabIndexer, SoulseekConfig, SoulseekIndexer};
use crate::error::IndexerError;
use crate::indexer::{Grabbable, Indexer, IndexerId};
use crate::session::Session;

/// Storage-agnostic per-instance configuration handed to [`build`].
///
/// This is plain data: the indexer layer is a lower adapter layer and must
/// not depend on `cider-storage`.
#[derive(Debug, Clone)]
pub struct TrackerConfig {
    /// Stable instance identifier (config-side, persisted).
    pub id: IndexerId,
    /// Operator-chosen display name.
    pub name: String,
    /// Base URL of the tracker's API or site root.
    pub base_url: Url,
    /// The typed credential this instance authenticates with.
    pub auth: IndexerAuth,
    /// The resolved authenticated session, when one has been provisioned /
    /// logged in and persisted. [`None`] before the first authentication or
    /// for no-session auth methods.
    pub session: Option<Session>,
    /// Categories this instance is configured to serve.
    pub categories: BTreeSet<IndexerCategory>,
    /// Per-request HTTP timeout override. [`None`] (the default) uses the
    /// shared `cider-http` client default.
    pub timeout: Option<Duration>,
    /// The connect-time egress guard every client the adapter builds carries
    /// ([`cider_http::egress`]): a tracker hostname, or a redirect hop, that
    /// resolves to an address the operator's policy refuses is never dialled.
    pub egress: EgressGuard,
}

impl TrackerConfig {
    /// Construct a config with no auth, no session and no categories, guarded
    /// by `egress`. Callers set `auth` / `session` / `categories` as needed.
    #[must_use]
    pub fn new(id: IndexerId, name: String, base_url: Url, egress: EgressGuard) -> Self {
        Self {
            id,
            name,
            base_url,
            auth: IndexerAuth::None,
            session: None,
            categories: BTreeSet::new(),
            timeout: None,
            egress,
        }
    }
}

/// Build a live [`Indexer`] from a stored kind + config.
///
/// # Errors
/// Returns whatever error the chosen adapter's constructor raises (e.g.
/// [`IndexerError::Other`] on HTTP-client init failure, or on a Soulseek URL
/// that is neither `http` nor `https`).
pub fn build(kind: TrackerKind, config: TrackerConfig) -> Result<Box<dyn Indexer>, IndexerError> {
    match kind {
        TrackerKind::Newznab | TrackerKind::Torznab => {
            NewznabIndexer::create(newznab_config(kind, config))
                .map(|indexer| -> Box<dyn Indexer> { Box::new(indexer) })
        }
        TrackerKind::Rutracker => super::rutracker::RutrackerIndexer::create(config)
            .map(|indexer| -> Box<dyn Indexer> { Box::new(indexer) }),
        TrackerKind::ThePirateBay => super::the_pirate_bay::ThePirateBayIndexer::create(config)
            .map(|indexer| -> Box<dyn Indexer> { Box::new(indexer) }),
        TrackerKind::InternetArchive => {
            super::internet_archive::InternetArchiveIndexer::create(config)
                .map(|indexer| -> Box<dyn Indexer> { Box::new(indexer) })
        }
        TrackerKind::Soulseek => soulseek_config(config)
            .and_then(SoulseekIndexer::create)
            .map(|indexer| -> Box<dyn Indexer> { Box::new(indexer) }),
    }
}

/// Build a live [`Grabbable`] from a stored kind + config, or [`None`] for a
/// kind whose `.torrent` download needs no authenticated byte-fetch.
///
/// RuTracker is the only cookie-authenticated private tracker cider supports: it
/// gates its `.torrent` download behind a session, so it alone implements
/// [`Grabbable`].
///
/// # Errors
/// Returns whatever error the chosen adapter's constructor raises (e.g.
/// [`IndexerError::Other`] on HTTP-client init failure).
pub fn build_grabbable(
    kind: TrackerKind,
    config: TrackerConfig,
) -> Result<Option<Box<dyn Grabbable>>, IndexerError> {
    match kind {
        TrackerKind::Rutracker => {
            super::rutracker::RutrackerIndexer::create(config).map(|indexer| {
                let boxed: Box<dyn Grabbable> = Box::new(indexer);
                Some(boxed)
            })
        }
        TrackerKind::Newznab
        | TrackerKind::Torznab
        | TrackerKind::ThePirateBay
        | TrackerKind::InternetArchive
        | TrackerKind::Soulseek => Ok(None),
    }
}

fn newznab_config(kind: TrackerKind, config: TrackerConfig) -> NewznabConfig {
    let api_key = api_key(&config.auth);
    NewznabConfig {
        id: config.id,
        name: config.name,
        base_url: config.base_url,
        api_key,
        protocol: kind.protocol(),
        categories: config.categories,
        timeout: config.timeout,
        egress: config.egress,
    }
}

// The adapter authenticates with the slskd API key it sends as an `X-API-Key` header; any other auth kind carries no key, so it runs key-less.
fn soulseek_config(config: TrackerConfig) -> Result<SoulseekConfig, IndexerError> {
    let api_key = api_key(&config.auth);
    let base_url = BaseUrl::new(config.base_url).map_err(|err| IndexerError::Other {
        source: Box::new(err),
    })?;
    Ok(SoulseekConfig {
        id: config.id,
        name: config.name,
        base_url,
        api_key,
        categories: config.categories,
        timeout: config.timeout,
        egress: config.egress,
    })
}

fn api_key(auth: &IndexerAuth) -> Option<String> {
    match auth {
        IndexerAuth::ApiKey(credential) => Some(credential.key().to_owned()),
        IndexerAuth::None
        | IndexerAuth::SessionCookie(_)
        | IndexerAuth::FormLogin(_)
        | IndexerAuth::CaptchaGatedCookie(_) => None,
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use url::Url;
    use wiremock::matchers::{any, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use cider_core::{
        ApiKeyCredential, IndexerAuth, IndexerCategory, ReleaseProtocol, TrackerKind,
    };
    use cider_http::test_util;

    use super::{TrackerConfig, build, build_grabbable, newznab_config};
    use crate::error::IndexerError;
    use crate::indexer::IndexerId;
    use crate::request::SearchRequest;

    fn config_for(name: &str) -> TrackerConfig {
        TrackerConfig::new(
            IndexerId::new(1),
            name.to_owned(),
            Url::parse("https://tracker.example/api").expect("base url"),
            test_util::open_egress(),
        )
    }

    fn cookie_config(name: &str) -> TrackerConfig {
        use cider_core::CaptchaCookieCredential;
        let mut config = config_for(name);
        config.auth =
            IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new("c=1".to_owned()));
        config
    }

    #[tokio::test]
    async fn build_grabbable_returns_some_for_cookie_trackers() {
        let kind = TrackerKind::Rutracker;
        let grabbable = build_grabbable(kind, cookie_config(kind.as_str()))
            .expect("cookie tracker builds a grabbable");
        assert!(grabbable.is_some(), "{kind} must build a Grabbable");
    }

    #[tokio::test]
    async fn build_grabbable_returns_none_for_newznab_and_public_kinds() {
        for kind in [
            TrackerKind::Newznab,
            TrackerKind::Torznab,
            TrackerKind::ThePirateBay,
            TrackerKind::InternetArchive,
        ] {
            let grabbable =
                build_grabbable(kind, config_for(kind.as_str())).expect("non-cookie kind builds");
            assert!(grabbable.is_none(), "{kind} must not be a Grabbable");
        }
    }

    #[tokio::test]
    async fn newznab_kind_builds_a_live_indexer() {
        let indexer = build(TrackerKind::Newznab, config_for("nzb")).expect("newznab builds");
        assert_eq!("nzb", indexer.name());
    }

    #[tokio::test]
    async fn torznab_kind_builds_a_live_indexer() {
        let indexer = build(TrackerKind::Torznab, config_for("tzb")).expect("torznab builds");
        assert_eq!("tzb", indexer.name());
    }

    #[tokio::test]
    async fn rutracker_kind_builds_a_live_indexer() {
        let kind = TrackerKind::Rutracker;
        let indexer = build(kind, config_for(kind.as_str())).expect("rutracker builds");
        assert_eq!(kind.as_str(), indexer.name());
    }

    #[tokio::test]
    async fn soulseek_kind_builds_only_over_http() {
        let indexer = build(TrackerKind::Soulseek, config_for("slskd")).expect("soulseek builds");
        assert_eq!("slskd", indexer.name());

        let mut config = config_for("slskd");
        config.base_url = Url::parse("ftp://slskd.local:5030").expect("url");
        assert!(
            matches!(
                build(TrackerKind::Soulseek, config),
                Err(IndexerError::Other { .. })
            ),
            "an slskd URL that is not http(s) is refused at build"
        );
    }

    #[tokio::test]
    async fn public_tracker_kinds_build_live_indexers() {
        let public = [TrackerKind::ThePirateBay, TrackerKind::InternetArchive];
        for kind in public {
            let indexer =
                build(kind, config_for(kind.as_str())).expect("public tracker kind builds");
            assert_eq!(kind.as_str(), indexer.name());
        }
    }

    const MIXED_FEED: &str = r#"<?xml version="1.0"?><rss><channel>
        <item>
            <title>Some.Movie.2021.1080p.WEB-DL.x264-GROUP</title>
            <enclosure url="https://indexer.example/getnzb/1.nzb" length="1500000000"/>
            <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
            <torznab:attr name="category" value="2040"/>
        </item>
        <item>
            <title>Some.Movie.2021.720p.WEB-DL.x264-GROUP</title>
            <enclosure url="magnet:?xt=urn:btih:abc" length="900000000"/>
            <pubDate>Wed, 12 May 2021 10:00:00 +0000</pubDate>
            <torznab:attr name="category" value="2040"/>
        </item>
    </channel></rss>"#;

    async fn protocols_served_by(kind: TrackerKind) -> Vec<(String, ReleaseProtocol)> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(ResponseTemplate::new(200).set_body_string(MIXED_FEED))
            .mount(&server)
            .await;
        let mut config = TrackerConfig::new(
            IndexerId::new(1),
            "feed".to_owned(),
            Url::parse(&format!("{}/api", server.uri())).expect("base url"),
            test_util::open_egress(),
        );
        config.categories = BTreeSet::from([IndexerCategory::MoviesHD]);
        let indexer = build(kind, config).expect("the indexer builds");
        indexer
            .search(SearchRequest {
                query: "some movie".to_owned(),
                categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                limit: None,
                tv: None,
            })
            .await
            .expect("the feed parses")
            .releases
            .into_iter()
            .map(|release| (release.download_url.scheme().to_owned(), release.protocol))
            .collect()
    }

    #[tokio::test]
    async fn a_search_a_bot_challenge_answers_is_challenged_on_every_adapter() {
        for kind in [
            TrackerKind::ThePirateBay,
            TrackerKind::InternetArchive,
            TrackerKind::Newznab,
            TrackerKind::Soulseek,
        ] {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(
                    ResponseTemplate::new(403)
                        .append_header("cf-mitigated", "challenge")
                        .set_body_string("<html><title>Just a moment...</title></html>"),
                )
                .mount(&server)
                .await;
            let mut config = TrackerConfig::new(
                IndexerId::new(1),
                kind.as_str().to_owned(),
                Url::parse(&format!("{}/api", server.uri())).expect("base url"),
                test_util::open_egress(),
            );
            config.categories = BTreeSet::from([IndexerCategory::MoviesHD]);
            let err = build(kind, config)
                .expect("the indexer builds")
                .search(SearchRequest {
                    query: "some movie".to_owned(),
                    categories: BTreeSet::from([IndexerCategory::MoviesHD]),
                    limit: None,
                    tv: None,
                })
                .await
                .expect_err("a challenged search fails");
            assert!(
                matches!(err, IndexerError::Challenged { status } if status == 403),
                "{kind}: a challenged search is Challenged with its 403, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_newznab_indexer_tags_its_releases_usenet() {
        assert_eq!(
            ("https".to_owned(), ReleaseProtocol::Usenet),
            protocols_served_by(TrackerKind::Newznab).await[0],
            "a newznab release link is an NZB",
        );
    }

    #[tokio::test]
    async fn a_torznab_indexer_tags_its_releases_torrent() {
        assert_eq!(
            vec![
                ("https".to_owned(), ReleaseProtocol::Torrent),
                ("magnet".to_owned(), ReleaseProtocol::Torrent),
            ],
            protocols_served_by(TrackerKind::Torznab).await,
            "every torznab release is a torrent",
        );
    }

    #[test]
    fn new_config_defaults_to_no_auth_and_no_session() {
        let config = config_for("x");
        assert_eq!(IndexerAuth::None, config.auth);
        assert_eq!(None, config.session);
    }

    #[test]
    fn newznab_projection_derives_api_key_from_api_key_auth() {
        let mut config = config_for("nzb");
        config.auth = IndexerAuth::ApiKey(ApiKeyCredential::new("topsecret".to_owned()));
        assert_eq!(
            Some("topsecret".to_owned()),
            newznab_config(TrackerKind::Newznab, config).api_key
        );
    }

    #[test]
    fn newznab_projection_has_no_key_for_no_auth() {
        assert_eq!(
            None,
            newznab_config(TrackerKind::Newznab, config_for("nzb")).api_key
        );
    }
}
