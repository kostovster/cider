use std::error::Error;

use cider_common::error::CiderError;
use cider_common::path::percent_decode;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{IndexerAuth, TrackerKind};
use cider_download::{CopyFault, DownloadError, ReleaseUrl};
use cider_http::egress::EgressGuard;
use cider_indexers::Session;
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{NewIndexer, Storage};
use url::ParseError;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::adapters;
use crate::error::SearchServiceError;
use crate::fixtures::{
    NZB_BYTES, REDIRECT_MAGNET, TORRENT_BYTES, create_indexer_of_kind, dialling_cache,
    qbit_add_mock, qbit_capturing_add_mock, with_qbit,
};
use crate::service::{GrabRelease, SearchService};

// The adapter sends exactly this `Cookie` on a grab.
const RUTRACKER_COOKIE: &str = "bb_session=abc";

#[test]
fn parse_release_url_accepts_magnet_and_http_schemes() {
    assert!(super::parse_release_url("magnet:?xt=urn:btih:abc").is_ok());
    assert!(super::parse_release_url("http://tracker.example/dl/1.torrent").is_ok());
    assert!(super::parse_release_url("https://tracker.example/dl/1.torrent?apikey=k").is_ok());
}

#[test]
fn parse_release_url_rejects_a_non_torrent_scheme() {
    // `ftp:`/`file:` parse as URLs but are not a fetchable `.torrent` target;
    // the enqueue path must reject them rather than attempt an outbound fetch.
    assert!(matches!(
        super::parse_release_url("ftp://evil.example/payload"),
        Err(SearchServiceError::Invalid(_))
    ));
    assert!(matches!(
        super::parse_release_url("file:///etc/passwd"),
        Err(SearchServiceError::Invalid(_))
    ));
}

// A malformed `.torrent` URL carrying an indexer apikey must not surface the
// apikey in the parse error (rendered into the API envelope / grab-error log).
#[test]
fn parse_release_url_error_does_not_leak_the_apikey() {
    const SECRET_APIKEY: &str = "supersecretapikey";
    // A space in the host makes `Url::parse` fail while the apikey rides in
    // the query — the exact shape that would leak before redaction.
    let bad_url = format!("http://bad host/dl/file.torrent?apikey={SECRET_APIKEY}");
    let err = super::parse_release_url(&bad_url).expect_err("malformed url must fail to parse");
    assert!(
        !err.to_string().contains(SECRET_APIKEY),
        "the apikey must not appear in the parse error: {err}",
    );
}

// A link can carry the indexer's key in its path as well as its query, so a
// refusal names what is wrong with the link, never the link.
#[test]
fn parse_release_url_never_echoes_a_link_it_refuses() {
    const PATH_KEY: &str = "pathsecretkey0123456789";
    let refusals = [
        (
            format!("http://idx.example:99999/getnzb/{PATH_KEY}/1.nzb"),
            "invalid request: release URL is not a valid URL: invalid port number",
        ),
        (
            format!("ftp://idx.example/getnzb/{PATH_KEY}/1.nzb"),
            "invalid request: release URL scheme `ftp` is not a magnet: URI, an http(s) \
                 .torrent or .nzb URL, or an slsk:// peer-folder URI",
        ),
    ];
    for (link, expected) in refusals {
        let err = super::parse_release_url(&link).expect_err("the link is refused");
        assert_eq!(expected, err.to_string(), "the refusal of {link}");
    }
}

#[test]
fn a_release_url_that_does_not_parse_keeps_the_parse_error_as_its_source() {
    let err = super::parse_release_url("http://idx.example:99999/1.nzb")
        .expect_err("the port is out of range");
    let source = Error::source(&err).and_then(|source| source.downcast_ref::<ParseError>());
    assert_eq!(
        Some(&ParseError::InvalidPort),
        source,
        "the refusal carries the URL parser's own error",
    );
    assert!(
        matches!(
            CiderError::from(err),
            CiderError::BadRequest(body)
                if body == "release URL is not a valid URL: invalid port number"
        ),
        "the 400 body is unchanged",
    );
}

#[tokio::test]
async fn a_grab_through_an_indexer_whose_url_does_not_parse_keeps_the_parse_error() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            ..test_util::new_indexer(
                "rt",
                TrackerKind::Rutracker,
                "http://tracker.example:99999/forum/",
                &[],
            )
        })
        .await
        .expect("create indexer");
    let release = super::parse_release_url("http://tracker.example/dl/1.torrent")
        .expect("an http .torrent URL parses");

    let err = super::resolve_release_content_for_indexer(
        &storage,
        Some("rt"),
        release,
        100,
        &EgressPolicy::new(true),
    )
    .await
    .expect_err("an indexer URL that does not parse builds no grabbable");

    let source = Error::source(&err).and_then(|source| source.downcast_ref::<ParseError>());
    assert_eq!(
        Some(&ParseError::InvalidPort),
        source,
        "the refusal carries the URL parser's own error",
    );
    assert_eq!(
        "invalid request: indexer URL: invalid port number",
        err.to_string(),
        "the refusal's text is unchanged",
    );
    assert!(
        matches!(
            CiderError::from(err),
            CiderError::BadRequest(body) if body == "indexer URL: invalid port number"
        ),
        "the 400 body is unchanged",
    );
    storage.close().await;
}

#[test]
fn parse_release_url_accepts_slsk_and_preserves_the_peer_case() {
    // slsk://<pct-enc peer>/<pct-enc dir> classifies to PeerFolder with both
    // fields percent-decoded; the case-sensitive peer and the verbatim
    // (backslash) share path must survive.
    let release = super::parse_release_url("slsk://MixedCasePeer/Music%5CFLAC%5CAlbum")
        .expect("slsk:// must classify");
    assert!(
        matches!(
            &release,
            cider_download::ReleaseUrl::PeerFolder { peer, remote_dir }
                if peer == "MixedCasePeer" && remote_dir == r"Music\FLAC\Album"
        ),
        "expected a decoded PeerFolder, got {release:?}",
    );
}

#[test]
fn parse_release_url_rejects_a_malformed_slsk_uri() {
    for bad in [
        "slsk://peer-no-separator",
        "slsk:///dir-only",
        "slsk://peer/",
        "slsk://peer/dir%2",
    ] {
        assert!(
            matches!(
                super::parse_release_url(bad),
                Err(SearchServiceError::Invalid(_))
            ),
            "{bad} must be rejected",
        );
    }
}

#[test]
fn parse_release_url_rejects_control_bytes_in_slsk_segments() {
    // A control byte in either decoded segment is refused at the seam
    // (log/terminal-injection + NUL-in-path hazard), whatever the escape.
    for bad in [
        "slsk://pe%00er/dir",
        "slsk://pe%0Aer/dir",
        "slsk://pe%1Ber/dir",
        "slsk://peer/di%00r",
        "slsk://peer/di%0Ar",
        "slsk://peer/di%1Br",
    ] {
        assert!(
            matches!(
                super::parse_release_url(bad),
                Err(SearchServiceError::Invalid(_))
            ),
            "{bad} must be rejected",
        );
    }
}

#[test]
fn percent_decode_handles_escapes_literals_and_bad_input() {
    assert_eq!(Some("a/b".to_owned()), percent_decode("a%2Fb"));
    assert_eq!(Some(r"a\b".to_owned()), percent_decode("a%5Cb"));
    assert_eq!(Some("a b".to_owned()), percent_decode("a%20b"));
    // `+` is a literal in a path segment, never a space.
    assert_eq!(Some("a+b".to_owned()), percent_decode("a+b"));
    // Truncated and non-hex escapes fail closed.
    assert_eq!(None, percent_decode("a%2"));
    assert_eq!(None, percent_decode("a%2G"));
}

#[tokio::test]
async fn persisted_session_is_loaded_into_the_built_config() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let created = storage
        .indexers()
        .create(&test_util::new_indexer(
            "private",
            TrackerKind::Newznab,
            "https://tracker.example/api",
            &[2040],
        ))
        .await
        .expect("create indexer");
    let session = Session::new("uid=1; pass=abc".to_owned(), Some(9_999));
    let blob = serde_json::to_vec(&session).expect("serialize session");
    storage
        .tracker_sessions()
        .upsert(created.id, &blob, Some(9_999), 100)
        .await
        .expect("upsert session");

    let loaded = super::load_session_for(&storage, created.id)
        .await
        .expect("load session")
        .expect("session present");
    assert_eq!(session, loaded);

    let built = adapters::build_indexer(&created, Some(loaded), &EgressPolicy::new(true))
        .expect("build indexer");
    assert_eq!("private", built.name());
    storage.close().await;
}

#[tokio::test]
async fn absent_session_loads_as_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let created = storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::None,
            ..test_util::new_indexer(
                "no-session",
                TrackerKind::Newznab,
                "https://tracker.example/api",
                &[2040],
            )
        })
        .await
        .expect("create indexer");
    assert_eq!(
        None,
        super::load_session_for(&storage, created.id)
            .await
            .expect("load")
    );
    storage.close().await;
}

#[tokio::test]
async fn a_non_torrent_grab_payload_is_rejected_before_enqueue() {
    // A tracker that answers a `.torrent` GET with a `200` HTML error
    // page (Cloudflare challenge, expired-passkey / login page, rate-limit
    // page) must not have that payload handed to qBittorrent as a torrent —
    // enqueue would fail opaquely with a 415. The fetch validates the bytes are
    // a bencoded metainfo file and fails visibly naming the served host +
    // content-type, so the operator sees WHICH indexer served garbage.
    let TestStorage { storage, dir: _dir } = storage().await;
    with_qbit(&storage, &qbit_add_mock().await).await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/1.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "<!doctype html><html><body>Attention Required! Cloudflare</body></html>".as_bytes(),
            "text/html",
        ))
        .mount(&tracker)
        .await;
    let download_url = format!("{}/dl/1.torrent", tracker.uri());

    let err = SearchService::new(&storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Some.Album.2024".to_owned(),
                download_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a non-torrent payload must be rejected before enqueue");
    assert!(
        matches!(err, SearchServiceError::Fetch(_)),
        "expected a Fetch rejection, got {err:?}",
    );
    let msg = err.to_string();
    assert!(
        msg.contains("non-torrent payload") && msg.contains("text/html"),
        "message must name the payload problem and content-type, got: {msg}",
    );
    assert!(
        storage
            .grab_history()
            .list()
            .await
            .expect("list")
            .is_empty(),
        "a rejected fetch records no grab",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_fetches_torrent_and_sends_bytes_as_file_part() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // The `.torrent` fetch endpoint, served by the same mock server.
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    let torrent_url = format!("{}/dl/file.torrent", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: torrent_url,
                indexer: Some("primary".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect("grab");
    assert_eq!("grabbed", ack.status);

    let body = captured.lock().expect("lock add body").clone();
    // The multipart body must carry the torrent as a file part under the
    // `torrents` field (synchronous registration), never the URL under
    // `urls` (the unreliable async path).
    let needle_part = b"name=\"torrents\"";
    let needle_url = b"name=\"urls\"";
    assert!(
        body.windows(needle_part.len()).any(|w| w == needle_part),
        "add body must contain a `torrents` file part",
    );
    assert!(
        !body.windows(needle_url.len()).any(|w| w == needle_url),
        "add body must NOT fall back to the `urls` field",
    );
    assert!(
        body.windows(TORRENT_BYTES.len())
            .any(|w| w == TORRENT_BYTES),
        "add body must contain the fetched torrent bytes verbatim",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_hands_qbittorrent_the_magnet_a_torrent_link_redirects_to() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // Prowlarr answers the download link of a magnet-only tracker's release
    // with a redirect to the magnet, served here by the same mock server.
    Mock::given(method("GET"))
        .and(path("/1/download"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    let link = format!("{}/1/download?apikey=key&file=The.Matrix", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: link,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("a grab whose link redirects to a magnet succeeds");
    assert_eq!("grabbed", ack.status);

    let body = captured.lock().expect("lock add body").clone();
    let urls_field = b"name=\"urls\"";
    assert!(
        body.windows(urls_field.len()).any(|w| w == urls_field),
        "the add carries the release in the `urls` field",
    );
    assert!(
        body.windows(REDIRECT_MAGNET.len())
            .any(|w| w == REDIRECT_MAGNET.as_bytes()),
        "the add carries the magnet the link redirects to verbatim",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_torrent_fetch_does_not_follow_cross_host_redirect() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // The `.torrent` URL 302-redirects to a different host. A cross-host
    // hop is an SSRF vector and must be stopped: the fetch fails closed and
    // the grab returns a `Fetch` error rather than enqueuing anything.
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://cross-host.invalid/evil.torrent"),
        )
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    let torrent_url = format!("{}/dl/file.torrent", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Evil".to_owned(),
                download_url: torrent_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("cross-host redirect must abort the grab");
    assert!(matches!(err, SearchServiceError::Fetch(_)));
    assert!(
        captured.lock().expect("lock add body").is_empty(),
        "no add request may be sent when the fetch is blocked",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_torrent_fetch_does_not_follow_same_host_port_shift_redirect() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // The `.torrent` URL 302-redirects to the SAME host on a different port.
    // The host matches but the origin (scheme+host+port) does not, so the
    // apikey-bearing URL would be replayed to a different endpoint — a
    // credential-leak / SSRF vector. The same-origin policy must stop it.
    let host = server
        .uri()
        .replace("http://", "")
        .split(':')
        .next()
        .expect("host")
        .to_owned();
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("http://{host}:1/evil.torrent")),
        )
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;

    let torrent_url = format!("{}/dl/file.torrent", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Evil".to_owned(),
                download_url: torrent_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("same-host port-shift redirect must abort the grab");
    assert!(matches!(err, SearchServiceError::Fetch(_)));
    assert!(
        captured.lock().expect("lock add body").is_empty(),
        "no add request may be sent when the redirect is blocked",
    );
    storage.close().await;
}

// Resolve the `.torrent` at `link`, a release of no named indexer, under the private-egress opt-in.
async fn resolve_torrent(storage: &Storage, link: &str) -> Result<ReleaseUrl, SearchServiceError> {
    super::resolve_release_content_for_indexer(
        storage,
        None,
        super::parse_release_url(link).expect("an http .torrent link parses"),
        100,
        &EgressPolicy::new(true),
    )
    .await
}

async fn redirecting_indexer(location: &str) -> MockServer {
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", location))
        .expect(1)
        .mount(&indexer)
        .await;
    indexer
}

#[tokio::test]
async fn a_torrent_link_redirecting_to_a_magnet_resolves_to_that_magnet() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = redirecting_indexer(REDIRECT_MAGNET).await;

    let resolved = resolve_torrent(
        &storage,
        &format!("{}/1/download?apikey=key", indexer.uri()),
    )
    .await
    .expect("a redirect to a magnet resolves the release");

    let ReleaseUrl::Magnet(magnet) = resolved else {
        panic!("the release resolves to the magnet its link redirects to: {resolved:?}");
    };
    assert_eq!(REDIRECT_MAGNET, magnet);
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_link_redirecting_to_a_magnet_without_xt_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for location in [
        "magnet:?dn=The.Matrix.1999.1080p&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce",
        "magnet:?xt=&dn=The.Matrix.1999.1080p",
    ] {
        let indexer = redirecting_indexer(location).await;

        let result = resolve_torrent(&storage, &format!("{}/1/download", indexer.uri())).await;

        assert!(
            matches!(&result, Err(SearchServiceError::Fetch(message))
                if message == "torrent fetch returned status 301 Moved Permanently"),
            "a redirect to {location} fails the fetch: {result:?}",
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn a_torrent_link_redirecting_to_another_origin_is_still_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let indexer = redirecting_indexer(&format!("{}/dl/file.torrent", elsewhere.uri())).await;

    let result = resolve_torrent(&storage, &format!("{}/1/download", indexer.uri())).await;

    assert!(
        matches!(&result, Err(SearchServiceError::Fetch(message))
            if message == "torrent fetch returned status 301 Moved Permanently"),
        "a redirect to another origin fails the fetch: {result:?}",
    );
    // `elsewhere`'s `expect(0)` verifies on drop: the redirect was not followed.
    storage.close().await;
}

#[tokio::test]
async fn torrent_fetch_error_does_not_leak_the_apikey_in_the_url() {
    const SECRET_APIKEY: &str = "supersecretapikey";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    with_qbit(&storage, &server).await;
    // A `.torrent` URL on a port with no listener (connection refused) carries
    // the indexer apikey as a query param. The transport error must NOT carry
    // the URL — reqwest's error Display would otherwise embed the credential.
    // The private-egress opt-in lets the loopback client and URL through, so
    // the grab reaches that transport error.
    let torrent_url = format!("http://127.0.0.1:1/dl/file.torrent?apikey={SECRET_APIKEY}");
    let service = SearchService::new(&storage, dialling_cache());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Refused".to_owned(),
                download_url: torrent_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a refused connection must abort the grab");
    let SearchServiceError::Fetch(message) = err else {
        panic!("the grab fails on the .torrent fetch's transport error: {err}");
    };
    assert!(
        !message.contains(SECRET_APIKEY),
        "the apikey must not appear in the fetch error: {message}",
    );
    storage.close().await;
}

// A `.torrent` URL comes from an indexer, so the fetch seam checks it
// against the operator's egress policy before dialling, like a stored
// indexer URL: without the private-egress opt-in a loopback tracker is
// never contacted.
#[tokio::test]
async fn a_torrent_url_the_egress_policy_refuses_is_never_fetched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(0)
        .mount(&tracker)
        .await;
    let release = super::parse_release_url(&format!("{}/dl/file.torrent", tracker.uri()))
        .expect("an http .torrent URL parses");

    let err = super::resolve_release_content_for_indexer(
        &storage,
        None,
        release,
        100,
        &EgressPolicy::default(),
    )
    .await
    .expect_err("a loopback .torrent URL is refused without the opt-in");

    match err {
        SearchServiceError::ReleaseEgressBlocked(reason) => assert!(
            reason.contains("release download url host must not be a loopback or private address"),
            "the refusal names the release URL and the private-host rule: {reason}",
        ),
        other => panic!("expected an egress refusal, got {other:?}"),
    }
    // The tracker's `expect(0)` verifies on drop: nothing was dialled.
    storage.close().await;
}

fn nzb_link(raw: &str) -> ReleaseUrl {
    ReleaseUrl::NzbFile {
        url: url::Url::parse(raw).expect("the NZB URL parses"),
        content: None,
    }
}

async fn nzb_indexer(response: ResponseTemplate) -> MockServer {
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(response)
        .mount(&indexer)
        .await;
    indexer
}

// Resolve the `.nzb` at `link` under the private-egress opt-in.
async fn resolve_nzb(storage: &Storage, link: &str) -> Result<ReleaseUrl, SearchServiceError> {
    super::resolve_release_content_for_indexer(
        storage,
        None,
        nzb_link(link),
        100,
        &EgressPolicy::new(true),
    )
    .await
}

fn fetch_failure(result: Result<ReleaseUrl, SearchServiceError>) -> String {
    match result {
        Err(SearchServiceError::Fetch(message)) => message,
        other => panic!("expected the NZB fetch to fail, got {other:?}"),
    }
}

#[tokio::test]
async fn the_resolver_fetches_an_nzb_and_inlines_its_bytes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/getnzb/1.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
        .expect(1)
        .mount(&indexer)
        .await;
    let link = format!("{}/getnzb/1.nzb", indexer.uri());

    let resolved = resolve_nzb(&storage, &link)
        .await
        .expect("the NZB is fetched");

    assert!(
        matches!(&resolved, ReleaseUrl::NzbFile { url, content: Some(bytes) }
            if url.as_str() == link && bytes.as_ref() == NZB_BYTES),
        "the NZB bytes are inlined on the same link: {resolved:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_fetch_names_a_newznab_error_behind_an_xml_prolog() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = nzb_indexer(
        ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Incorrect user credentials"/>"#
                .as_slice(),
            "application/xml",
        ),
    )
    .await;

    let message =
        fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

    assert_eq!(
        format!(
            "NZB fetch from {}/<redacted>: the indexer answered error 100: Incorrect user credentials",
            indexer.uri()
        ),
        message,
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_fetch_refuses_a_non_nzb_body_naming_the_host() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = nzb_indexer(ResponseTemplate::new(200).set_body_raw(
        "<!doctype html><html><body>Rate limited</body></html>".as_bytes(),
        "text/html",
    ))
    .await;

    let message =
        fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

    assert_eq!(
        format!(
            "NZB fetch from {}/<redacted> returned a non-NZB payload (content-type: text/html; \
                 body starts: <!doctype html><html><body>Rate limited</body></)",
            indexer.uri()
        ),
        message,
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_fetch_whose_markup_breaks_after_its_root_refuses_the_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = nzb_indexer(
        ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="&quot;movie.mkv&quot;"><segments>"#
                .as_slice(),
            "application/x-nzb",
        ),
    )
    .await;

    let result = resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await;

    let expected = format!(
        "NZB fetch from {}/<redacted>: the NZB breaks at byte 136: it ends before </nzb>",
        indexer.uri()
    );
    assert!(
        matches!(
            &result,
            Err(SearchServiceError::Download(DownloadError::CopyRefused {
                reason,
                fault: CopyFault::Release,
            })) if *reason == expected
        ),
        "the broken NZB is refused as the copy's fault: {result:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_fetch_does_not_follow_a_cross_origin_redirect() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let elsewhere = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let indexer = nzb_indexer(ResponseTemplate::new(302).insert_header(
        "location",
        format!("{}/getnzb/1.nzb", elsewhere.uri()).as_str(),
    ))
    .await;

    let result = resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await;

    assert!(
        matches!(&result, Err(SearchServiceError::Fetch(_))),
        "a redirect to another origin fails the fetch: {result:?}",
    );
    // `elsewhere`'s `expect(0)` verifies on drop: the redirect was not followed.
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_link_redirecting_to_a_magnet_is_still_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer =
        nzb_indexer(ResponseTemplate::new(301).insert_header("location", REDIRECT_MAGNET)).await;

    let message =
        fetch_failure(resolve_nzb(&storage, &format!("{}/getnzb/1.nzb", indexer.uri())).await);

    assert_eq!(
        format!(
            "NZB fetch from {}/<redacted>: the indexer answered status 301 Moved Permanently",
            indexer.uri()
        ),
        message,
    );
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_fetch_refuses_an_egress_blocked_host() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
        .expect(0)
        .mount(&indexer)
        .await;

    let err = super::resolve_release_content_for_indexer(
        &storage,
        None,
        nzb_link(&format!("{}/getnzb/1.nzb", indexer.uri())),
        100,
        &EgressPolicy::default(),
    )
    .await
    .expect_err("a loopback NZB link is refused without the opt-in");

    assert!(
        matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason)
            if reason.contains("release download url host must not be a loopback or private address")),
        "the refusal names the release URL and the private-host rule: {err:?}",
    );
    // The indexer's `expect(0)` verifies on drop: nothing was dialled.
    storage.close().await;
}

#[tokio::test]
async fn an_nzb_link_with_a_path_key_never_reaches_a_log_or_error() {
    const PATH_KEY: &str = "pathsecretkey0123456789";
    let TestStorage { storage, dir: _dir } = storage().await;
    let refusals = [
        ResponseTemplate::new(200).set_body_raw(b"<html>nope</html>".as_slice(), "text/html"),
        ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0"?><error code="429" description="Request limit reached"/>"#
                .as_slice(),
            "application/xml",
        ),
        ResponseTemplate::new(503),
    ];
    let mut origins_and_messages = Vec::new();
    for refusal in refusals {
        let indexer = nzb_indexer(refusal).await;
        let link = format!(
            "{}/getnzb/{PATH_KEY}/123.nzb?apikey={PATH_KEY}",
            indexer.uri()
        );
        origins_and_messages.push((
            indexer.uri(),
            fetch_failure(resolve_nzb(&storage, &link).await),
        ));
    }
    let unreachable = format!("http://127.0.0.1:1/getnzb/{PATH_KEY}/123.nzb");
    origins_and_messages.push((
        "http://127.0.0.1:1".to_owned(),
        fetch_failure(resolve_nzb(&storage, &unreachable).await),
    ));

    for (origin, message) in origins_and_messages {
        assert!(
            message.starts_with(&format!("NZB fetch from {origin}/<redacted>")),
            "the failure names the link by its origin: {message}",
        );
        assert!(
            !message.contains(PATH_KEY) && !message.contains("getnzb"),
            "neither the path nor the query of the link appears: {message}",
        );
    }
    storage.close().await;
}

// A grab whose `.torrent` URL points at the cloud-metadata address is
// refused outright, opt-in or not — an indexer cannot turn a grab into a
// request to the link-local metadata service.
#[tokio::test]
async fn a_grab_of_a_link_local_torrent_url_is_refused_before_any_dial() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = qbit_add_mock().await;
    with_qbit(&storage, &server).await;
    let service = SearchService::new(&storage, dialling_cache());

    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Metadata".to_owned(),
                download_url: "http://169.254.169.254/latest/meta-data.torrent".to_owned(),
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a link-local .torrent URL aborts the grab");

    assert!(
        matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason) if reason.contains("link-local")),
        "the grab is refused by the egress guard, not a failed dial: {err}",
    );
    storage.close().await;
}

// `localhost` and every name under it always resolve to the local host
// (RFC 6761), so they are refused as loopback without the private-egress
// opt-in — before anything is resolved or dialled.
#[tokio::test]
async fn a_localhost_torrent_url_is_refused_without_the_private_opt_in() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(0)
        .mount(&tracker)
        .await;
    let port = tracker.address().port();

    for host in ["localhost", "LocalHost.", "api.localhost", "api.localhost."] {
        let release = super::parse_release_url(&format!("http://{host}:{port}/dl/file.torrent"))
            .expect("an http .torrent URL parses");
        let err = super::resolve_release_content_for_indexer(
            &storage,
            None,
            release,
            100,
            &EgressPolicy::default(),
        )
        .await
        .expect_err("a localhost .torrent URL is refused without the opt-in");
        assert!(
            matches!(&err, SearchServiceError::ReleaseEgressBlocked(reason) if reason.contains("loopback")),
            "{host} is refused as the loopback address it names: {err}",
        );
    }
    // The tracker's `expect(0)` verifies on drop: nothing was dialled.
    storage.close().await;
}

// The egress guard `fetch_release_file` is handed for `policy`, answering the tracker name with `addresses` instead of asking DNS.
fn release_guard(allow_private: bool, addresses: Vec<std::net::IpAddr>) -> EgressGuard {
    EgressGuard::for_policy(EgressPolicy::new(allow_private), super::RELEASE_URL_LABEL).with_lookup(
        move |_name| {
            let answer = addresses.clone();
            Box::pin(async move { Ok(answer) })
        },
    )
}

// A hostname is judged by every address it resolves to, exactly as a
// literal address would be: a name an indexer points at loopback, a LAN range
// or the cloud-metadata address is refused before any dial, and one hiding a
// single internal address among public ones is refused too. The connection
// uses the addresses judged, so the permitted case reaches the mock tracker
// by a name no real resolver knows.
#[tokio::test]
async fn a_release_host_is_judged_by_every_address_it_resolves_to() {
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .mount(&tracker)
        .await;
    let url = url::Url::parse(&format!(
        "http://tracker.example:{}/dl/file.torrent",
        tracker.address().port()
    ))
    .expect("a hostname URL parses");
    for (addresses, allow_private, refused) in [
        (vec!["127.0.0.1"], false, true),
        (vec!["127.0.0.1"], true, false),
        (vec!["10.1.2.3"], false, true),
        (vec!["169.254.169.254"], true, true),
        (vec!["93.184.216.34", "192.168.1.9"], false, true),
    ] {
        let resolved = addresses
            .iter()
            .map(|address| address.parse().expect("a literal address parses"))
            .collect();
        let verdict = super::fetch_release_file::<super::Served>(
            &url,
            release_guard(allow_private, resolved),
        )
        .await;
        if refused {
            assert!(
                matches!(&verdict, Err(SearchServiceError::ReleaseEgressBlocked(reason)) if reason.contains("release download url")),
                "{addresses:?} with allow_private={allow_private} is refused: {verdict:?}",
            );
        } else {
            assert!(
                matches!(&verdict, Ok(super::Served::File(bytes)) if bytes.as_ref() == TORRENT_BYTES),
                "{addresses:?} with allow_private={allow_private} is fetched: {verdict:?}",
            );
        }
    }
}

// A name that does not resolve cannot be judged, so it is not fetched.
#[tokio::test]
async fn a_release_host_that_does_not_resolve_is_not_fetched() {
    let url =
        url::Url::parse("http://tracker.example/dl/file.torrent").expect("a hostname URL parses");
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lookup_asked = std::sync::Arc::clone(&asked);
    let guard = EgressGuard::for_policy(EgressPolicy::new(true), super::RELEASE_URL_LABEL)
        .with_lookup(move |_name| {
            lookup_asked.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(std::io::Error::other("no such host")) })
        });
    let verdict = super::fetch_release_file::<super::Served>(&url, guard).await;
    assert!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        "the release host is resolved through the guard's lookup",
    );
    assert!(
        matches!(&verdict, Err(SearchServiceError::Fetch(reason)) if reason.starts_with("connect:")),
        "an unresolvable host fails the fetch at connect, not before: {verdict:?}",
    );
}

// The indexer is looked up by name / host at grab time.
async fn seed_rutracker(storage: &Storage, server: &MockServer, name: &str) -> i64 {
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::CaptchaGatedCookie(cider_core::CaptchaCookieCredential::new(
                RUTRACKER_COOKIE.to_owned(),
            )),
            ..test_util::new_indexer(
                name,
                TrackerKind::Rutracker,
                &format!("{}/", server.uri()),
                &[2040],
            )
        })
        .await
        .expect("create rutracker indexer")
        .id
}

#[tokio::test]
async fn grab_routes_through_grabbable_when_indexer_is_a_cookie_tracker() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // The `.torrent` endpoint answers only when the provisioned session
    // cookie is present: a cookie-blind GET would miss this mock entirely.
    Mock::given(method("GET"))
        .and(path("/download.php"))
        .and(header("cookie", RUTRACKER_COOKIE))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    seed_rutracker(&storage, &server, "rut").await;

    let torrent_url = format!("{}/download.php?id=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Cyrillic.Movie.1080p".to_owned(),
                download_url: torrent_url,
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect("grab routed through the cookie tracker");
    assert_eq!("grabbed", ack.status);
    let body = captured.lock().expect("lock add body").clone();
    assert!(
        body.windows(TORRENT_BYTES.len())
            .any(|w| w == TORRENT_BYTES),
        "the cookie-authenticated torrent bytes must reach qBittorrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_resolves_indexer_by_host_when_label_absent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    Mock::given(method("GET"))
        .and(path("/download.php"))
        .and(header("cookie", RUTRACKER_COOKIE))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    seed_rutracker(&storage, &server, "rut").await;

    // No indexer label (the RSS-loop shape): the resolver must match the
    // release URL host against the enabled indexer's configured host.
    let torrent_url = format!("{}/download.php?id=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Cyrillic.Movie.1080p".to_owned(),
                download_url: torrent_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect("grab routed through the cookie tracker by host");
    let body = captured.lock().expect("lock add body").clone();
    assert!(
        body.windows(TORRENT_BYTES.len())
            .any(|w| w == TORRENT_BYTES),
        "host-resolved cookie torrent bytes must reach qBittorrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_ambiguous_host_match_without_label_fails_closed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    Mock::given(method("GET"))
        .and(path("/download.php"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    // Two enabled cookie indexers share the mock host. With no label the
    // resolver cannot tell which account's session to apply, so it must fail
    // closed rather than guess and replay the wrong cookie.
    seed_rutracker(&storage, &server, "rut-a").await;
    seed_rutracker(&storage, &server, "rut-b").await;

    let torrent_url = format!("{}/download.php?id=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Ambiguous".to_owned(),
                download_url: torrent_url,
                indexer: None,
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("an ambiguous host match must fail closed");
    match err {
        SearchServiceError::Invalid(reason) => {
            assert!(
                reason.contains("ambiguous indexer host match"),
                "got: {reason}"
            );
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
    assert!(
        captured.lock().expect("lock add body").is_empty(),
        "no grab may be enqueued when the host match is ambiguous",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_falls_back_to_cookie_blind_fetch_for_torznab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    // A torznab indexer is not a Grabbable; its `.torrent` is fetched
    // cookie-blind. The endpoint must NOT require a cookie.
    Mock::given(method("GET"))
        .and(path("/dl/file.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .expect(1)
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "tz",
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("create torznab indexer");

    let torrent_url = format!("{}/dl/file.torrent", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1080p".to_owned(),
                download_url: torrent_url,
                indexer: Some("tz".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect("torznab grab uses the cookie-blind fetch");
    assert_eq!("grabbed", ack.status);
    let body = captured.lock().expect("lock add body").clone();
    assert!(
        body.windows(TORRENT_BYTES.len())
            .any(|w| w == TORRENT_BYTES),
        "torznab torrent bytes must reach qBittorrent unchanged",
    );
    storage.close().await;
}

fn parsed(raw: &str) -> ReleaseUrl {
    super::parse_release_url(raw).expect("the release URL parses")
}

#[derive(Debug, PartialEq, Eq)]
struct Classified {
    variant: &'static str,
    url: String,
}

// `release`'s variant and URL; asserts nothing was fetched.
fn shape(release: &ReleaseUrl) -> Classified {
    let (variant, url) = match release {
        ReleaseUrl::Magnet(uri) => ("magnet", uri.clone()),
        ReleaseUrl::TorrentFile { url, content } => {
            assert!(content.is_none(), "classification fetches nothing");
            ("torrent", url.to_string())
        }
        ReleaseUrl::NzbFile { url, content } => {
            assert!(content.is_none(), "classification fetches nothing");
            ("nzb", url.to_string())
        }
        ReleaseUrl::PeerFolder { peer, remote_dir } => {
            ("peer folder", format!("{peer}/{remote_dir}"))
        }
    };
    Classified { variant, url }
}

#[tokio::test]
async fn a_newznab_release_classifies_as_an_nzb_by_label() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://indexer.example/api".to_owned(),
    )
    .await;
    let link = "https://links.example/getnzb/1.nzb?apikey=k";

    let classified = super::classify_release_for_indexer(&storage, Some("usenet"), parsed(link))
        .await
        .expect("the release classifies");

    assert_eq!(
        Classified {
            variant: "nzb",
            url: link.to_owned(),
        },
        shape(&classified)
    );
    storage.close().await;
}

#[tokio::test]
async fn a_newznab_release_classifies_as_an_nzb_by_host() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://indexer.example/api".to_owned(),
    )
    .await;
    let link = "https://indexer.example/getnzb/1.nzb?apikey=k";

    let classified = super::classify_release_for_indexer(&storage, None, parsed(link))
        .await
        .expect("the release classifies");

    assert_eq!(
        Classified {
            variant: "nzb",
            url: link.to_owned(),
        },
        shape(&classified)
    );
    storage.close().await;
}

#[tokio::test]
async fn a_magnet_from_a_newznab_row_is_a_torrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://indexer.example/api".to_owned(),
    )
    .await;
    let magnet = "magnet:?xt=urn:btih:deadbeef";

    let classified = super::classify_release_for_indexer(&storage, Some("usenet"), parsed(magnet))
        .await
        .expect("the release classifies");

    assert_eq!(
        Classified {
            variant: "magnet",
            url: magnet.to_owned(),
        },
        shape(&classified)
    );
    storage.close().await;
}

#[tokio::test]
async fn a_torznab_release_classifies_as_a_torrent_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "tz",
        TrackerKind::Torznab,
        "https://tracker.example/api".to_owned(),
    )
    .await;
    let link = "https://tracker.example/dl/1.torrent?apikey=k";

    let classified = super::classify_release_for_indexer(&storage, Some("tz"), parsed(link))
        .await
        .expect("the release classifies");

    assert_eq!(
        Classified {
            variant: "torrent",
            url: link.to_owned(),
        },
        shape(&classified)
    );
    storage.close().await;
}

#[tokio::test]
async fn an_unmatched_http_release_stays_a_torrent_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://indexer.example/api".to_owned(),
    )
    .await;
    let link = "https://elsewhere.example/dl/1.torrent";

    let classified = super::classify_release_for_indexer(&storage, None, parsed(link))
        .await
        .expect("the release classifies");

    assert_eq!(
        Classified {
            variant: "torrent",
            url: link.to_owned(),
        },
        shape(&classified)
    );
    storage.close().await;
}

#[tokio::test]
async fn classification_fails_closed_when_two_indexers_share_the_host() {
    let TestStorage { storage, dir: _dir } = storage().await;
    create_indexer_of_kind(
        &storage,
        "usenet",
        TrackerKind::Newznab,
        "https://shared.example/api".to_owned(),
    )
    .await;
    create_indexer_of_kind(
        &storage,
        "tz",
        TrackerKind::Torznab,
        "https://shared.example/torznab".to_owned(),
    )
    .await;

    let err = super::classify_release_for_indexer(
        &storage,
        None,
        parsed("https://shared.example/getnzb/1.nzb"),
    )
    .await
    .expect_err("a host two indexers share cannot tell the protocol");

    assert!(
        matches!(&err, SearchServiceError::Invalid(reason) if reason.starts_with("ambiguous indexer host match")),
        "the refusal asks for an indexer label: {err:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_magnet_is_unchanged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    with_qbit(&storage, &server).await;
    // A cookie tracker is configured, but a magnet must short-circuit before
    // any indexer lookup or HTTP fetch — no `.torrent` endpoint is mounted,
    // so any fetch attempt would fail the grab.
    seed_rutracker(&storage, &server, "rut").await;

    let service = SearchService::new(&storage, dialling_cache());
    let ack = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Magnet.Release".to_owned(),
                download_url: "magnet:?xt=urn:btih:deadbeef".to_owned(),
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect("magnet grab succeeds without any fetch");
    assert_eq!("grabbed", ack.status);
    let body = captured.lock().expect("lock add body").clone();
    let urls_field = b"name=\"urls\"";
    assert!(
        body.windows(urls_field.len()).any(|w| w == urls_field),
        "a magnet must be enqueued via the urls field, not fetched",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_cookie_tracker_fetch_error_leaks_no_credentials() {
    const SECRET_APIKEY: &str = "supersecretapikey";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    with_qbit(&storage, &server).await;
    // A RuTracker indexer whose base host matches the unreachable download
    // host, so the grab routes through the cookie adapter and fails on a
    // refused connection. Neither the apikey (in the URL query) nor the
    // session cookie may appear in the surfaced error.
    storage
        .indexers()
        .create(&NewIndexer {
            auth: IndexerAuth::CaptchaGatedCookie(cider_core::CaptchaCookieCredential::new(
                "bb_session=secretcookie".to_owned(),
            )),
            ..test_util::new_indexer(
                "rut",
                TrackerKind::Rutracker,
                "http://127.0.0.1:1/",
                &[2040],
            )
        })
        .await
        .expect("create rutracker indexer");

    let torrent_url = format!("http://127.0.0.1:1/forum/dl.php?apikey={SECRET_APIKEY}");
    let service = SearchService::new(&storage, crate::AdapterCache::default());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Refused".to_owned(),
                download_url: torrent_url,
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect_err("a refused cookie-tracker fetch must abort the grab");
    let message = err.to_string();
    assert!(
        !message.contains(SECRET_APIKEY),
        "the apikey must not appear in the fetch error: {message}",
    );
    assert!(
        !message.contains("secretcookie"),
        "the session cookie must not appear in the fetch error: {message}",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_persists_resolved_session_when_none_stored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    Mock::given(method("GET"))
        .and(path("/forum/dl.php"))
        .and(header("cookie", RUTRACKER_COOKIE))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    // No stored session: the adapter resolves the provisioned cookie into a
    // session during the grab, and the write-back must persist it so a later
    // grab reuses it instead of re-resolving.
    let indexer_id = seed_rutracker(&storage, &server, "rut").await;
    assert!(
        storage
            .tracker_sessions()
            .get(indexer_id)
            .await
            .expect("get session")
            .is_none(),
        "precondition: no session stored before the grab",
    );

    let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Movie".to_owned(),
                download_url: torrent_url,
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            4242,
        )
        .await
        .expect("grab succeeds and persists the session");

    let stored = storage
        .tracker_sessions()
        .get(indexer_id)
        .await
        .expect("get session")
        .expect("session persisted after grab");
    let persisted: Session = serde_json::from_slice(&stored.session).expect("deserialize");
    assert_eq!(Session::new(RUTRACKER_COOKIE.to_owned(), None), persisted);
    storage.close().await;
}

#[tokio::test]
async fn grab_does_not_rewrite_an_unchanged_session() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    qbit_capturing_add_mock(&server, std::sync::Arc::clone(&captured)).await;
    Mock::given(method("GET"))
        .and(path("/forum/dl.php"))
        .and(header("cookie", RUTRACKER_COOKIE))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES))
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    let indexer_id = seed_rutracker(&storage, &server, "rut").await;
    // Pre-seed a session equal to the one the adapter will use, so the grab
    // finds nothing to refresh and must not churn the row.
    let session = Session::new(RUTRACKER_COOKIE.to_owned(), None);
    let blob = serde_json::to_vec(&session).expect("serialize");
    storage
        .tracker_sessions()
        .upsert(indexer_id, &blob, None, 1)
        .await
        .expect("seed session");

    let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Movie".to_owned(),
                download_url: torrent_url,
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            4242,
        )
        .await
        .expect("grab succeeds with the stored session");

    let stored = storage
        .tracker_sessions()
        .get(indexer_id)
        .await
        .expect("get session")
        .expect("session still present");
    assert_eq!(
        blob, stored.session,
        "an unchanged session must not be rewritten",
    );
    storage.close().await;
}

#[tokio::test]
async fn grab_failure_does_not_persist_a_session() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    // The download endpoint returns a logged-out page, so the captcha-gated
    // adapter fails with a re-provision error and writes no session.
    Mock::given(method("GET"))
        .and(path("/forum/dl.php"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(fixture_rutracker_logged_out()))
        .mount(&server)
        .await;
    with_qbit(&storage, &server).await;
    let indexer_id = seed_rutracker(&storage, &server, "rut").await;

    let torrent_url = format!("{}/forum/dl.php?t=1", server.uri());
    let service = SearchService::new(&storage, dialling_cache());
    let err = service
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "Movie".to_owned(),
                download_url: torrent_url,
                indexer: Some("rut".to_owned()),
            },
            None,
            None,
            4242,
        )
        .await
        .expect_err("a logged-out grab must fail");
    assert!(matches!(err, SearchServiceError::Fetch(_)), "got {err:?}");
    assert!(
        storage
            .tracker_sessions()
            .get(indexer_id)
            .await
            .expect("get session")
            .is_none(),
        "a failed grab must not persist a session",
    );
    storage.close().await;
}

// HTML without the `id="logged-in-username"` marker, so the adapter's structural check treats it as a login wall.
fn fixture_rutracker_logged_out() -> Vec<u8> {
    b"<html><body><form id=\"login-form\">login</form></body></html>".to_vec()
}
