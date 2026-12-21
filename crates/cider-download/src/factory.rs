//! Storage-agnostic per-instance config and the kind → [`DownloadClient`]
//! factory.
//!
//! The factory owns the `cider-http`
//! construction details (retry policy) so orchestrators and the API layer
//! never depend on `cider-http` directly.

use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_core::{DownloadClientAuthKind, DownloadClientKind};
use cider_http::egress::EgressGuard;
use cider_http::retry::DEFAULT_POLICY;
use url::Url;

use crate::client::{DownloadClient, DownloadClientId, DownloadError};
use crate::nzbget::{NzbgetClient, NzbgetLogin};
use crate::path_mapping::PathMappings;
use crate::qbittorrent::{QbitAuth, QbitClient, QbitConfig};
use crate::sabnzbd::SabnzbdClient;
use crate::soulseek::SoulseekClient;

const UNSUPPORTED_SCHEME: &str = "unsupported download-client URL scheme";
const SABNZBD_WITHOUT_KEY: &str = "SABnzbd needs its API key";
const NZBGET_WITHOUT_LOGIN: &str = "NZBGet needs a username and password";

/// Whether a client may create cider's category in a daemon that lacks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryWrites {
    /// Create it at a health check and before an enqueue.
    CreateWhenMissing,
    /// Never write it.
    Never,
}

/// Storage-agnostic per-instance configuration handed to [`build`].
///
/// Plain data: the download layer is an adapter layer and must not depend
/// on `cider-storage`.
#[derive(Debug, Clone)]
pub struct DownloadClientConfig {
    /// Stable instance identifier (config-side, persisted).
    pub id: DownloadClientId,
    /// Operator-chosen display name.
    pub name: String,
    /// Web API base URL (`http://host:port` / `https://host:port`).
    pub url: url::Url,
    /// How the client authenticates.
    pub auth_kind: DownloadClientAuthKind,
    /// Username, when in `password` mode.
    pub username: Option<SecretString>,
    /// Decrypted secret: the password in `password` mode, the API key in
    /// `api_key` mode.
    pub password: Option<SecretString>,
    /// Whether the client may create cider's category where the daemon lacks
    /// it.
    pub category_writes: CategoryWrites,
    /// Remote (container) → local (host) download-path translation. Empty is
    /// a pure no-op, the single-host default.
    pub path_mappings: PathMappings,
    /// Configured host downloads directory (`kind = soulseek`); `None` for kinds
    /// that reconstruct no local content path. The Soulseek reconstruction joins
    /// a completed folder name onto it to rebuild `content_path`.
    pub downloads_dir: Option<String>,
    /// The connect-time egress guard the client's HTTP client carries
    /// ([`cider_http::egress`]): a client hostname, or a redirect hop, that
    /// resolves to an address the operator's policy refuses is never dialled.
    pub egress: EgressGuard,
}

#[cfg(any(test, feature = "test-util"))]
impl DownloadClientConfig {
    /// Client 1 named `name` at `url` under `auth_kind`, holding no
    /// credential, path mapping or downloads directory, writing no category,
    /// behind a guard that refuses no address.
    #[must_use]
    pub fn for_test(name: &str, url: Url, auth_kind: DownloadClientAuthKind) -> Self {
        Self {
            id: DownloadClientId::new(1),
            name: name.to_owned(),
            url,
            auth_kind,
            username: None,
            password: None,
            category_writes: CategoryWrites::Never,
            path_mappings: PathMappings::default(),
            downloads_dir: None,
            egress: EgressGuard::new(|_address| None),
        }
    }
}

/// Build a live [`DownloadClient`] from a stored kind + config.
///
/// # Errors
/// Returns [`DownloadError::Rejected`] if the URL names a non-`http(s)`
/// scheme, or — in `password` mode — is missing the username
/// or password, when a SABnzbd client has no API key, or when an NZBGet client
/// lacks password mode with both credentials. Returns whatever the client's
/// constructor raises on HTTP client init failure.
pub fn build(
    kind: DownloadClientKind,
    config: DownloadClientConfig,
) -> Result<Box<dyn DownloadClient>, DownloadError> {
    match kind {
        DownloadClientKind::Qbittorrent => build_qbit(config).map(|client| {
            let boxed: Box<dyn DownloadClient> = Box::new(client);
            boxed
        }),
        DownloadClientKind::Soulseek => build_soulseek(config).map(|client| {
            let boxed: Box<dyn DownloadClient> = Box::new(client);
            boxed
        }),
        DownloadClientKind::Sabnzbd => build_sabnzbd(config).map(|client| {
            let boxed: Box<dyn DownloadClient> = Box::new(client);
            boxed
        }),
        DownloadClientKind::Nzbget => build_nzbget(config).map(|client| {
            let boxed: Box<dyn DownloadClient> = Box::new(client);
            boxed
        }),
    }
}

// NZBGet logs in with a username and password on every call, so both are
// required.
fn build_nzbget(config: DownloadClientConfig) -> Result<NzbgetClient, DownloadError> {
    let base_url = http_base(config.url)?;
    let credential = |value: Option<SecretString>| value.filter(|value| !value.expose().is_empty());
    match (
        config.auth_kind,
        credential(config.username),
        credential(config.password),
    ) {
        (DownloadClientAuthKind::Password, Some(username), Some(password)) => NzbgetClient::new(
            config.id,
            config.name,
            &base_url,
            NzbgetLogin::new(username, password),
            config.path_mappings,
            config.egress,
        ),
        _ => Err(DownloadError::Rejected {
            reason: NZBGET_WITHOUT_LOGIN.to_owned(),
        }),
    }
}

// `config.password` holds SABnzbd's API key.
fn build_sabnzbd(config: DownloadClientConfig) -> Result<SabnzbdClient, DownloadError> {
    let base_url = http_base(config.url)?;
    let api_key = config
        .password
        .filter(|key| !key.expose().is_empty())
        .ok_or_else(|| DownloadError::Rejected {
            reason: SABNZBD_WITHOUT_KEY.to_owned(),
        })?;
    SabnzbdClient::new(
        config.id,
        config.name,
        &base_url,
        api_key,
        config.category_writes,
        config.path_mappings,
        config.egress,
    )
}

fn http_base(url: Url) -> Result<BaseUrl, DownloadError> {
    BaseUrl::new(url).map_err(|refused| DownloadError::Rejected {
        reason: format!("{UNSUPPORTED_SCHEME} `{}`", refused.scheme()),
    })
}

// The API key rides the shared encrypted-secret slot (`password`); only the URL scheme is validated (slskd is addressed by its base URL as-is).
fn build_soulseek(config: DownloadClientConfig) -> Result<SoulseekClient, DownloadError> {
    let base_url = http_base(config.url)?;
    SoulseekClient::create(
        config.id,
        config.name,
        base_url,
        config.password.map(|key| key.expose().to_owned()),
        config.downloads_dir.map(std::path::PathBuf::from),
        config.path_mappings,
        config.egress,
    )
}

// The URL is taken as written, its port and path included, so a portless URL
// reaches 80 or 443 and a reverse proxy's sub-path holds the Web API.
fn build_qbit(config: DownloadClientConfig) -> Result<QbitClient, DownloadError> {
    let auth = resolve_auth(&config)?;
    QbitClient::create(
        config.id,
        config.name,
        QbitConfig {
            base_url: http_base(config.url)?,
            auth,
            path_mappings: config.path_mappings,
        },
        DEFAULT_POLICY,
        config.egress,
    )
}

fn resolve_auth(config: &DownloadClientConfig) -> Result<QbitAuth, DownloadError> {
    match config.auth_kind {
        DownloadClientAuthKind::Subnet => Ok(QbitAuth::SubnetWhitelist),
        DownloadClientAuthKind::Password => {
            let username = config
                .username
                .as_ref()
                .map(|username| username.expose().to_owned())
                .ok_or_else(|| DownloadError::Rejected {
                    reason: "password auth requires a username".to_owned(),
                })?;
            let password = config
                .password
                .clone()
                .ok_or_else(|| DownloadError::Rejected {
                    reason: "password auth requires a password".to_owned(),
                })?;
            Ok(QbitAuth::Credentials { username, password })
        }
        DownloadClientAuthKind::ApiKey => Err(DownloadError::Rejected {
            reason: format!(
                "unsupported download-client auth mode `{}`",
                config.auth_kind
            ),
        }),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::config::SecretString;
    use url::Url;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{DownloadClientAuthKind, DownloadClientConfig, DownloadClientKind, build};
    use crate::client::DownloadError;

    fn config(auth_kind: DownloadClientAuthKind) -> DownloadClientConfig {
        DownloadClientConfig::for_test(
            "qbit",
            Url::parse("http://127.0.0.1:8082").expect("url"),
            auth_kind,
        )
    }

    #[test]
    fn building_sabnzbd_requires_an_api_key() {
        for password in [None, Some(SecretString::new(""))] {
            let mut cfg = config(DownloadClientAuthKind::ApiKey);
            cfg.password = password;
            assert!(
                matches!(
                    build(DownloadClientKind::Sabnzbd, cfg),
                    Err(DownloadError::Rejected { reason }) if reason == "SABnzbd needs its API key"
                ),
                "a SABnzbd client without its key is refused"
            );
        }
        let mut cfg = config(DownloadClientAuthKind::ApiKey);
        cfg.password = Some(SecretString::new("sab-key"));
        let client = build(DownloadClientKind::Sabnzbd, cfg).expect("builds with its key");
        assert_eq!(
            "qbit",
            client.name(),
            "the client carries its configured name"
        );
    }

    #[test]
    fn building_nzbget_requires_username_and_password() {
        let credentials =
            |auth_kind: DownloadClientAuthKind, username: Option<&str>, password: Option<&str>| {
                let mut cfg = config(auth_kind);
                cfg.username = username.map(SecretString::new);
                cfg.password = password.map(SecretString::new);
                cfg
            };
        let password = DownloadClientAuthKind::Password;
        for cfg in [
            credentials(password, None, Some("secret")),
            credentials(password, Some(""), Some("secret")),
            credentials(password, Some("nzbget"), None),
            credentials(password, Some("nzbget"), Some("")),
            credentials(
                DownloadClientAuthKind::Subnet,
                Some("nzbget"),
                Some("secret"),
            ),
        ] {
            assert!(
                matches!(
                    build(DownloadClientKind::Nzbget, cfg),
                    Err(DownloadError::Rejected { reason }) if reason == "NZBGet needs a username and password"
                ),
                "an NZBGet client without both credentials is refused"
            );
        }
        let client = build(
            DownloadClientKind::Nzbget,
            credentials(password, Some("nzbget"), Some("secret")),
        )
        .expect("builds with both credentials");
        assert_eq!("qbit", client.name());
    }

    #[test]
    fn the_config_debug_never_shows_its_credentials() {
        let mut cfg = config(DownloadClientAuthKind::Password);
        cfg.username = Some(SecretString::new("MARK-user"));
        cfg.password = Some(SecretString::new("MARK-secret"));

        let rendered = format!("{cfg:?}");

        assert!(
            !rendered.contains("MARK-user") && !rendered.contains("MARK-secret"),
            "the credentials are hidden: {rendered}"
        );
    }

    #[tokio::test]
    async fn a_qbittorrent_behind_a_sub_path_is_reached_under_it() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/qbit/api/v2/app/webapiVersion"))
            .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
            .expect(2)
            .mount(&server)
            .await;
        for sub_path in ["/qbit", "/qbit/"] {
            let mut cfg = config(DownloadClientAuthKind::Subnet);
            cfg.url = Url::parse(&format!("{}{sub_path}", server.uri())).expect("url");
            let client = build(DownloadClientKind::Qbittorrent, cfg).expect("builds");

            client
                .health()
                .await
                .unwrap_or_else(|err| panic!("{sub_path} is honoured: {err:?}"));
        }
    }

    #[tokio::test]
    async fn a_session_cookie_scoped_to_the_sub_path_is_replayed_without_a_second_login() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/qbit/api/v2/auth/login"))
            .and(body_string_contains("username="))
            .and(body_string_contains("password="))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("set-cookie", "SID=sub-path-sid; HttpOnly; path=/qbit/")
                    .set_body_string("Ok."),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/qbit/api/v2/app/webapiVersion"))
            .respond_with(|request: &Request| {
                let replayed = request
                    .headers
                    .get("cookie")
                    .and_then(|value| value.to_str().ok())
                    == Some("SID=sub-path-sid");
                if replayed {
                    ResponseTemplate::new(200).set_body_string("2.11.2")
                } else {
                    ResponseTemplate::new(403)
                }
            })
            .mount(&server)
            .await;
        let mut cfg = config(DownloadClientAuthKind::Password);
        cfg.url = Url::parse(&format!("{}/qbit", server.uri())).expect("url");
        cfg.username = Some(SecretString::new("admin"));
        cfg.password = Some(SecretString::new("secret"));
        let client = build(DownloadClientKind::Qbittorrent, cfg).expect("builds");

        client.health().await.expect("the probe logs in once");
        client
            .health()
            .await
            .expect("the next probe carries the cookie and needs no login");
    }

    #[test]
    fn only_a_soulseek_client_keeps_a_network_session() {
        let built = |kind: DownloadClientKind,
                     auth_kind: DownloadClientAuthKind,
                     username: Option<&str>,
                     password: Option<&str>| {
            let mut cfg = config(auth_kind);
            cfg.username = username.map(SecretString::new);
            cfg.password = password.map(SecretString::new);
            build(kind, cfg).expect("the client builds")
        };
        let clients = [
            built(
                DownloadClientKind::Qbittorrent,
                DownloadClientAuthKind::Subnet,
                None,
                None,
            ),
            built(
                DownloadClientKind::Soulseek,
                DownloadClientAuthKind::ApiKey,
                None,
                Some("slskd-key"),
            ),
            built(
                DownloadClientKind::Sabnzbd,
                DownloadClientAuthKind::ApiKey,
                None,
                Some("sab-key"),
            ),
            built(
                DownloadClientKind::Nzbget,
                DownloadClientAuthKind::Password,
                Some("nzbget"),
                Some("secret"),
            ),
        ];
        assert_eq!(
            vec![false, true, false, false],
            clients
                .iter()
                .map(|client| client.network_session().is_some())
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn subnet_mode_builds_a_live_client() {
        let client = build(
            DownloadClientKind::Qbittorrent,
            config(DownloadClientAuthKind::Subnet),
        )
        .expect("builds");
        assert_eq!("qbit", client.name());
    }

    #[test]
    fn build_sabnzbd_rejects_a_non_http_scheme() {
        let mut cfg = config(DownloadClientAuthKind::ApiKey);
        cfg.password = Some(SecretString::new("sab-key"));
        cfg.url = Url::parse("ftp://sab.local:8080").expect("url");
        assert!(
            matches!(
                build(DownloadClientKind::Sabnzbd, cfg),
                Err(DownloadError::Rejected { reason }) if reason == "unsupported download-client URL scheme `ftp`"
            ),
            "a SABnzbd client is reached over http(s) only"
        );
    }

    #[test]
    fn build_soulseek_rejects_a_non_http_scheme() {
        let mut cfg = config(DownloadClientAuthKind::ApiKey);
        cfg.password = Some(SecretString::new("slskd-key"));
        cfg.url = Url::parse("ftp://slskd.local:5030").expect("url");
        assert!(matches!(
            build(DownloadClientKind::Soulseek, cfg),
            Err(DownloadError::Rejected { .. })
        ));
    }

    #[test]
    fn password_mode_without_credentials_is_rejected() {
        match build(
            DownloadClientKind::Qbittorrent,
            config(DownloadClientAuthKind::Password),
        ) {
            Err(DownloadError::Rejected { .. }) => {}
            Err(other) => panic!("expected Rejected, got {other:?}"),
            Ok(_) => panic!("expected Rejected, got a live client"),
        }
    }

    #[test]
    fn a_qbittorrent_under_api_key_auth_is_rejected() {
        match build(
            DownloadClientKind::Qbittorrent,
            config(DownloadClientAuthKind::ApiKey),
        ) {
            Err(DownloadError::Rejected { reason }) => assert_eq!(
                "unsupported download-client auth mode `api_key`", reason,
                "qBittorrent has no API key"
            ),
            Err(other) => panic!("expected Rejected, got {other:?}"),
            Ok(_) => panic!("expected Rejected, got a live client"),
        }
    }
}
