//! Wiremock packs for the external boundaries: TMDB, a newznab indexer,
//! and a webhook subscriber.
//!
//! These are deliberately fixed to the "Fight Club" fixture (`tmdb 550`,
//! `imdb tt0137523`) the upstream crate tests already use, so an e2e reads
//! against one well-known record.
//!
//! The Usenet packs (a newznab feed serving an `.nzb`, SABnzbd, NZBGet) answer
//! with replies captured from live SABnzbd 5.1.3 and NZBGet 26.3 daemons.

use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{DownloadClientAuthKind, DownloadClientKind};
use cider_storage::{NewDownloadClient, PathMappingPair};
use serde_json::{Value, json};
use wiremock::matchers::{
    self, basic_auth, body_partial_json, method, path, path_regex, query_param,
    query_param_is_missing,
};
use wiremock::{Mock, MockBuilder, MockServer, Request, Respond, ResponseTemplate};

/// The TMDB id of the canonical fixture movie (Fight Club).
pub const FIXTURE_TMDB_ID: u32 = 550;
/// The IMDb id of the canonical fixture movie.
pub const FIXTURE_IMDB_ID: &str = "tt0137523";
/// The fixture movie's title.
pub const FIXTURE_TITLE: &str = "Fight Club";
/// The fixture movie's release year.
pub const FIXTURE_YEAR: u16 = 1999;

const TMDB_API_PREFIX: &str = "/3";
const NEWZNAB_PATH: &str = "/api";

/// The TMDB `movie/{id}` detail body for the fixture movie, with a per-region
/// `release_dates` block (US theatrical / digital / physical) so the
/// availability fields populate.
#[must_use]
pub fn tmdb_movie_body() -> serde_json::Value {
    json!({
        "id": FIXTURE_TMDB_ID,
        "title": FIXTURE_TITLE,
        "original_title": FIXTURE_TITLE,
        "release_date": "1999-10-15",
        "runtime": 139,
        "imdb_id": FIXTURE_IMDB_ID,
        "overview": "An insomniac office worker and a soap maker form an underground fight club.",
        "original_language": "en",
        "genres": [{ "id": 18, "name": "Drama" }, { "id": 53, "name": "Thriller" }],
        "poster_path": "/poster.jpg",
        "backdrop_path": "/backdrop.jpg",
        "release_dates": {
            "results": [
                {
                    "iso_3166_1": "US",
                    "release_dates": [
                        { "type": 3, "release_date": "1999-10-15T00:00:00.000Z", "certification": "R" },
                        { "type": 4, "release_date": "2000-04-11T00:00:00.000Z" },
                        { "type": 5, "release_date": "2000-06-06T00:00:00.000Z" }
                    ]
                }
            ]
        },
        "videos": {
            "results": [
                { "key": "SUXWAEX2jlg", "site": "YouTube", "type": "Trailer", "official": true }
            ]
        },
        "credits": {
            "cast": [
                { "name": "Edward Norton", "order": 0 },
                { "name": "Brad Pitt", "order": 1 }
            ]
        }
    })
}

/// The TMDB `search/movie` body returning the fixture movie as the single hit.
#[must_use]
pub fn tmdb_search_body() -> serde_json::Value {
    json!({
        "page": 1,
        "results": [
            {
                "id": FIXTURE_TMDB_ID,
                "title": FIXTURE_TITLE,
                "release_date": "1999-10-15",
                "overview": "An insomniac office worker and a soap maker form an underground fight club.",
                "poster_path": "/poster.jpg"
            }
        ]
    })
}

/// Start a TMDB mock serving the fixture movie's `search/movie` and
/// `movie/{id}` (with `release_dates,videos,credits`) endpoints.
///
/// Point a `TmdbProvider` at it with base url `<server.uri()>/3/`.
pub async fn tmdb_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{TMDB_API_PREFIX}/search/movie")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tmdb_search_body()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{TMDB_API_PREFIX}/movie/{FIXTURE_TMDB_ID}")))
        .and(query_param(
            "append_to_response",
            "release_dates,videos,credits",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(tmdb_movie_body()))
        .mount(&server)
        .await;
    server
}

/// A torznab feed with no item.
pub const EMPTY_FEED: &str = r#"<?xml version="1.0"?><rss><channel></channel></rss>"#;

/// One `<item>` of a torznab feed, as [`feed`] writes it.
pub struct FeedItem<'a> {
    pub title: &'a str,
    /// The enclosure's url.
    pub link: &'a str,
    /// The enclosure's length in bytes.
    pub length: u64,
    /// The enclosure's `type`; `None` writes no attribute.
    pub kind: Option<&'a str>,
    pub pub_date: String,
    /// `None` writes no seeders attribute.
    pub seeders: Option<u32>,
    pub category: u16,
    /// Markup written as given after the category attribute.
    pub extra: String,
}

/// An item typed `application/x-bittorrent`: 900 MB, published 2024-01-01,
/// 80 seeders.
#[must_use]
pub fn torznab_item<'a>(title: &'a str, link: &'a str, category: u16) -> FeedItem<'a> {
    FeedItem {
        title,
        link,
        length: 900_000_000,
        kind: Some("application/x-bittorrent"),
        pub_date: "Mon, 01 Jan 2024 00:00:00 +0000".to_owned(),
        seeders: Some(80),
        category,
        extra: String::new(),
    }
}

/// The torznab feed of `items`, in order. Nothing is escaped.
#[must_use]
pub fn feed(items: &[FeedItem<'_>]) -> String {
    let items: Vec<String> = items
        .iter()
        .map(|item| {
            let kind = item
                .kind
                .map_or_else(String::new, |kind| format!(r#" type="{kind}""#));
            let seeders = item.seeders.map_or_else(String::new, |count| {
                format!(r#"<torznab:attr name="seeders" value="{count}"/>"#)
            });
            format!(
                r#"<item><title>{}</title><enclosure url="{}" length="{}"{kind}/><pubDate>{}</pubDate>{seeders}<torznab:attr name="category" value="{}"/>{}</item>"#,
                item.title, item.link, item.length, item.pub_date, item.category, item.extra,
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><rss><channel>{}</channel></rss>"#,
        items.concat()
    )
}

/// Answer `GET /api?t=search` (and `q`, when given) with `body`, at the given
/// wiremock priority or the default.
pub async fn mount_search(server: &MockServer, q: Option<&str>, body: &str, priority: Option<u8>) {
    let search = Mock::given(method("GET"))
        .and(path(NEWZNAB_PATH))
        .and(query_param("t", "search"));
    let search = match q {
        Some(q) => search.and(query_param("q", q)),
        None => search,
    };
    let search = search.respond_with(ResponseTemplate::new(200).set_body_string(body));
    let search = match priority {
        Some(priority) => search.with_priority(priority),
        None => search,
    };
    search.mount(server).await;
}

/// Start a newznab indexer mock whose `t=search` returns one HD WEB-DL release
/// for the fixture movie, carrying `magnet_uri` as the download target.
///
/// Register it as a stored indexer with url `<server.uri()>/api`.
pub async fn newznab_mock(magnet_uri: &str) -> MockServer {
    let server = MockServer::start().await;
    let body = feed(&[FeedItem {
        length: 1_500_000_000,
        seeders: Some(120),
        ..torznab_item("Fight.Club.1999.1080p.WEB-DL.x264-FLUX", magnet_uri, 2040)
    }]);
    mount_search(&server, None, &body, None).await;
    mount_caps(&server).await;
    server
}

// The health probe issues `t=caps`; without this mount the probe 404s, the row is recorded `unhealthy`, and the default search fan-out skips the indexer — an artifact of an incomplete mock, not the scenario under test.
async fn mount_caps(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(NEWZNAB_PATH))
        .and(query_param("t", "caps"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"<?xml version="1.0"?><caps><server title="mock"/></caps>"#),
        )
        .mount(server)
        .await;
}

/// A newznab mock backing the artist-fallback picker test.
///
/// `t=search` returns an EMPTY channel for `q=album_query` (so the album-scoped
/// search comes up empty) and a single pack `<item>` for `q=artist_query` (so the
/// artist-level fallback surfaces it). `pack_url` is the pack's `.torrent`
/// enclosure — an http URL, so the pack verifier fetches and parses it;
/// `pack_title` should parse to a kept quality tier (e.g. carry `FLAC`).
pub async fn artist_fallback_newznab_mock(
    album_query: &str,
    artist_query: &str,
    pack_title: &str,
    pack_url: &str,
) -> MockServer {
    let server = MockServer::start().await;
    mount_caps(&server).await;
    mount_search(&server, Some(album_query), EMPTY_FEED, None).await;
    let pack = feed(&[torznab_item(pack_title, pack_url, 3040)]);
    mount_search(&server, Some(artist_query), &pack, None).await;
    server
}

/// Start a newznab indexer mock returning one TV release (backs the RSS sync).
///
/// The `t=search` response is a single HD TV WEB-DL `<item>` titled
/// `release_title`, carrying `magnet_uri` as the download target and the TV-HD
/// category (5040). Register it as a stored indexer with url `<server.uri()>/api`
/// and a TV category (e.g. `"5040"`).
pub async fn tv_newznab_mock(release_title: &str, magnet_uri: &str) -> MockServer {
    let server = MockServer::start().await;
    let body = feed(&[torznab_item(release_title, magnet_uri, 5040)]);
    mount_search(&server, None, &body, None).await;
    mount_caps(&server).await;
    server
}

/// The reason a search reports for an indexer [`newznab_error_mock`] serves.
pub const NEWZNAB_ERROR_REASON: &str =
    "indexer error: the indexer answered error 100: Incorrect user credentials";

/// Start a newznab indexer mock that answers every request with a newznab
/// `<error>` reply, so each search of it fails with [`NEWZNAB_ERROR_REASON`].
pub async fn newznab_error_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(NEWZNAB_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<error code="100" description="Incorrect user credentials"/>"#,
        ))
        .mount(&server)
        .await;
    server
}

/// Start a newznab indexer mock whose `t=search` always responds `500`.
pub async fn failing_newznab_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(NEWZNAB_PATH))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    server
}

/// Start a webhook subscriber mock that the production webhook bus can actually
/// deliver to, returning the server plus the URL to register it under.
///
/// A loopback-bound mock is no use here: the production SSRF guard
/// ([`cider_events::SafeWebhookUrl`]) rejects `127.0.0.1` as loopback even with
/// `allow_private`. Register the subscriber with
/// this URL with `webhooks_settings.allow_private` on to exercise real delivery.
///
/// 200s every POST to `hook_path`; delivered bodies are readable via
/// [`MockServer::received_requests`] for CloudEvents envelope assertions.
///
/// # Panics
/// Panics if no routable private IPv4 interface address can be determined (the
/// host has only loopback), since no SSRF-acceptable delivery target then exists,
/// or if the wildcard listener cannot bind.
// allow-reason: test-support setup; the bind / no-LAN failures are unrecoverable with no fallback and are documented in `# Panics`, mirroring the other mock builders that panic inside `MockServer::start`.
#[allow(clippy::expect_used)]
pub async fn webhook_mock_on_private_ip(hook_path: &str) -> (MockServer, String) {
    let ip = local_private_ipv4().expect(
        "a routable private (RFC 1918) IPv4 address is required so the production SSRF guard \
         accepts the wiremock subscriber under allow_private",
    );
    // Bind the wildcard so the listener answers on the LAN interface the binary
    // dials; the OS port is read back to build the registration URL.
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).expect("bind wildcard listener");
    let port = listener.local_addr().expect("listener addr").port();
    let server = MockServer::builder().listener(listener).start().await;
    Mock::given(method("POST"))
        .and(path(hook_path.to_owned()))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = format!("http://{ip}:{port}{hook_path}");
    (server, url)
}

fn local_private_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // A public anchor resolves the default-route source IP, which on a LAN host
    // is its RFC 1918 address; no packet is sent by connecting a UDP socket.
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(addr) if addr.is_private() && !addr.is_loopback() => Some(addr),
        _ => None,
    }
}

/// The qBittorrent info-hash a [`qbittorrent_mock`] reports for the staged
/// download (the `external_id` the grab returns and the import loop locates).
pub const QBIT_INFO_HASH: &str = "f1c1ab0bdeadbeefcafef00dba5eba11feedface";

/// Start a qBittorrent Web API mock standing in for the operator's download
/// client, in subnet-whitelist mode (no login round-trip).
///
/// It serves the endpoints the `cider-download` `QbitClient` calls: the
/// `app/webapiVersion` health probe, the `torrents/add` accept, and `torrents/info`.
/// `torrents/info` returns an empty queue until the first `torrents/add`, then a
/// single **completed** torrent named `torrent_name`, filed under
/// `category`, whose `save_path` is `save_path` (the staged download directory
/// the import loop walks for the feature file). The hash it reports is
/// [`QBIT_INFO_HASH`].
///
/// Register it as a stored `qbittorrent` download client (subnet auth, the
/// category mapped to itself) with `url = <server.uri()>`.
pub async fn qbittorrent_mock(category: &str, torrent_name: &str, save_path: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;

    // `added` flips on the first `torrents/add`. Before it, `torrents/info` is
    // empty (so the enqueue finds no duplicate); after it, the single completed
    // torrent appears (so the enqueue finds its torrent and the import loop picks
    // it up). The info responder reads it on every call.
    let added = Arc::new(AtomicBool::new(false));

    let add_flag = Arc::clone(&added);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &Request| {
            add_flag.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&server)
        .await;

    let info_flag = Arc::clone(&added);
    let completed = qbit_completed_info(category, torrent_name, save_path);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_req: &Request| {
            if info_flag.load(Ordering::SeqCst) {
                ResponseTemplate::new(200).set_body_json(json!([completed.clone()]))
            } else {
                ResponseTemplate::new(200).set_body_json(json!([]))
            }
        })
        .mount(&server)
        .await;

    server
}

/// Start a qBittorrent Web API mock that reports `torrent_name` as **completed
/// from the first poll** — no preceding `torrents/add` is required.
///
/// It still answers the `app/webapiVersion` health probe and
/// accepts a `torrents/add` (returning `Ok.`) so a client that does add still
/// works. Register it as a stored `qbittorrent` download client with
/// `url = <server.uri()>`.
pub async fn qbittorrent_mock_preloaded(
    category: &str,
    torrent_name: &str,
    save_path: &str,
) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/webapiVersion"))
        .respond_with(ResponseTemplate::new(200).set_body_string("2.11.2"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    let completed = qbit_completed_info(category, torrent_name, save_path);
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([completed])))
        .mount(&server)
        .await;
    server
}

// `uploading` maps to `Completed`, so the import loop treats the download as finished.
fn qbit_completed_info(category: &str, torrent_name: &str, save_path: &str) -> serde_json::Value {
    json!({
        "hash": QBIT_INFO_HASH,
        "name": torrent_name,
        "category": category,
        "progress": 1.0_f32,
        "state": "uploading",
        "size": 1_500_000_000_u64,
        "downloaded": 1_500_000_000_u64,
        "dlspeed": 0_u64,
        "eta": -1_i64,
        "save_path": save_path,
        // The caller stages this torrent's files directly under `save_path` (the
        // torrent's own directory), so content_path == save_path here. The import
        // scans content_path; pointing it at the staged dir mirrors real qBit for
        // a torrent whose save directory is its own content root.
        "content_path": save_path,
    })
}

const PLEX_SECTIONS_PREFIX: &str = "/library/sections/";

/// Start a Plex Media Server mock that accepts the settings-save token probe
/// (`GET /:/prefs`) and every library-section refresh
/// (`GET /library/sections/{id}/refresh`) with an empty `200`.
///
/// Exclusive rather than pooled (`MockServer::builder`), because callers count
/// exactly which refreshes it received via [`plex_refreshed_section_paths`] — a
/// pooled server can carry a previous test's stray request into the capture.
pub async fn plex_mock() -> MockServer {
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .and(path("/:/prefs"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/library/sections/[^/]+/refresh$"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

/// The request path of every Plex library-section call `server` received, in
/// arrival order (e.g. `["/library/sections/7/refresh"]`).
///
/// # Panics
/// Panics when request recording is off, which a [`plex_mock`] server never is.
// allow-reason: test-support assertion helper; recording is on by construction for a builder-started server, so a `None` is an unrecoverable harness defect documented in `# Panics`.
#[allow(clippy::expect_used)]
pub async fn plex_refreshed_section_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on for a builder-started Plex mock")
        .iter()
        .map(|request| request.url.path().to_owned())
        .filter(|path| path.starts_with(PLEX_SECTIONS_PREFIX))
        .collect()
}

/// The dashboard API key a [`jellyfin_mock`] answers to.
pub const JELLYFIN_API_KEY: &str = "0123456789abcdef0123456789abcdef";
/// The `ItemId` of the movies library a [`jellyfin_mock`] lists.
pub const JELLYFIN_MOVIES_ITEM_ID: &str = "f137a2dd21bbc1b99aa5c0f6bf02a805";
/// The `ItemId` of the TV library a [`jellyfin_mock`] lists.
pub const JELLYFIN_TV_ITEM_ID: &str = "a656b907eb3a73532e40e44b968d0225";
/// The `ItemId` of the music library a [`jellyfin_mock`] lists.
pub const JELLYFIN_MUSIC_ITEM_ID: &str = "7e64e319657a9516ec78490da03edccb";
const JELLYFIN_ITEMS_PREFIX: &str = "/Items/";

/// Start a Jellyfin 12.2.0 server mock with one movies, one TV and one music
/// library.
///
/// It answers the public identity (`GET /System/Info/Public`, no key), the
/// library listing (`GET /Library/VirtualFolders`) and every library refresh
/// (`POST /Items/{ItemId}/Refresh`, answered `204`). The listing and the
/// refreshes answer only a request carrying [`JELLYFIN_API_KEY`] in Jellyfin's
/// `Authorization` header; anything else is a `404`.
pub async fn jellyfin_mock() -> MockServer {
    // Exclusive rather than pooled, so `jellyfin_refreshed_item_paths` counts
    // only this test's refreshes.
    let server = MockServer::builder().start().await;
    let authorization = format!("MediaBrowser Token=\"{JELLYFIN_API_KEY}\"");
    Mock::given(method("GET"))
        .and(path("/System/Info/Public"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ServerName": "cider-test",
            "Version": "12.2.0",
            "ProductName": "Jellyfin Server",
            "Id": "45341ea891e64e2ca1863e70a2801362",
            "StartupWizardCompleted": true,
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .and(matchers::header("Authorization", authorization.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"Name": "Movies", "CollectionType": "movies", "ItemId": JELLYFIN_MOVIES_ITEM_ID},
            {"Name": "Shows", "CollectionType": "tvshows", "ItemId": JELLYFIN_TV_ITEM_ID},
            {"Name": "Music", "CollectionType": "music", "ItemId": JELLYFIN_MUSIC_ITEM_ID},
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/Items/[0-9a-f]{32}/Refresh$"))
        .and(matchers::header("Authorization", authorization.as_str()))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    server
}

/// The request path of every Jellyfin item refresh `server` received, in
/// arrival order (e.g. `["/Items/f137a2dd21bbc1b99aa5c0f6bf02a805/Refresh"]`).
///
/// # Panics
/// Panics when request recording is off, which a [`jellyfin_mock`] server
/// never is.
// allow-reason: test-support assertion helper; recording is on by construction for a builder-started server, so a `None` is an unrecoverable harness defect documented in `# Panics`.
#[allow(clippy::expect_used)]
pub async fn jellyfin_refreshed_item_paths(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on for a builder-started Jellyfin mock")
        .iter()
        .filter(|request| request.method == wiremock::http::Method::POST)
        .map(|request| request.url.path().to_owned())
        .filter(|path| path.starts_with(JELLYFIN_ITEMS_PREFIX))
        .collect()
}

const SABNZBD_API_KEY: &str = "SAB_TEST_KEY";
/// The completed-downloads directory the SABnzbd captures report.
pub const SABNZBD_COMPLETE_DIR: &str = "/config/Downloads/complete";
const NZBGET_USERNAME: &str = "nzbget";
const NZBGET_PASSWORD: &str = "nzbget-test-password";
const NZBGET_DEST_DIR: &str = "/downloads/completed";
/// The `.nzb` of the movie job `Cider.Good.Movie.2024` the SABnzbd and NZBGet
/// captures hold.
pub const MOVIE_NZB: &[u8] =
    include_bytes!("../fixtures/usenet/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.nzb");
/// The `.nzb` of the episode job `Cider.Long.Show.S01E01` the NZBGet captures
/// hold.
pub const EPISODE_NZB: &[u8] =
    include_bytes!("../fixtures/usenet/Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP.nzb");
/// The `.nzb` of the album post `Cider Test Band - Cider Album (2001) [FLAC]`:
/// its two FLAC tracks, an `.nfo` and two `.par2` files, each named.
pub const ALBUM_NZB: &[u8] =
    include_bytes!("../fixtures/usenet/Cider.Test.Band-Cider.Album-2001-FLAC.nzb");
/// The `.nzb` of the compilation post `Various Artists - Late Night Tales (2001)
/// [FLAC]`: three FLAC tracks of three artists, a `.par2` and an `.sfv`, each
/// named.
pub const COMPILATION_NZB: &[u8] =
    include_bytes!("../fixtures/usenet/Various.Artists-Late.Night.Tales-2001-FLAC.nzb");

const SABNZBD_API_PATH: &str = "/api";
const NZBGET_RPC_PATH: &str = "/jsonrpc";
const NZB_DOWNLOAD_PATH: &str = "/getnzb/1.nzb";
const NEWZNAB_SEARCH_OPS: [&str; 3] = ["search", "movie", "tvsearch"];

// The captures are the copies `cider-download` pins its adapter tests to, plus
// the per-job ones under `fixtures/usenet/`. Two replies are assembled rather
// than captured: `nzbget/history-episode-success.json` is the captured
// `SUCCESS/HEALTH` row of the one-file movie job, renamed to the captured
// `Cider.Long.Show.S01E01` job and given its sizes (no TV job finished in the
// live run), and the empty history and group lists the grab-gated mocks answer
// before an upload are captures with their rows removed.

const SABNZBD_CAPTURES: [(&str, &str); 12] = [
    (
        "addfile-ok.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/addfile-ok.json"),
    ),
    (
        "fullstatus.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/fullstatus.json"),
    ),
    (
        "get-cats-with-cider.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/get-cats-with-cider.json"),
    ),
    (
        "history-delete.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/history-delete.json"),
    ),
    (
        "history-failed.json",
        include_str!("../fixtures/usenet/sabnzbd/history-failed.json"),
    ),
    (
        "history-one-file.json",
        include_str!("../fixtures/usenet/sabnzbd/history-one-file.json"),
    ),
    (
        "history-post-processing.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/history-post-processing.json"),
    ),
    (
        "history-two-file.json",
        include_str!("../fixtures/usenet/sabnzbd/history-two-file.json"),
    ),
    (
        "queue-delete-absent.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/queue-delete-absent.json"),
    ),
    (
        "queue-downloading-multi.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/queue-downloading-multi.json"),
    ),
    (
        "queue-empty.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/queue-empty.json"),
    ),
    (
        "queue-globally-paused.json",
        include_str!("../../cider-download/tests/fixtures/sabnzbd/queue-globally-paused.json"),
    ),
];

const NZBGET_CAPTURES: [(&str, &str); 10] = [
    (
        "append-ok.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/append-ok.json"),
    ),
    (
        "config.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/config.json"),
    ),
    (
        "history-episode-success.json",
        include_str!("../fixtures/usenet/nzbget/history-episode-success.json"),
    ),
    (
        "history-failures.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/history-failures.json"),
    ),
    (
        "history-success.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/history-success.json"),
    ),
    (
        "listgroups-dead-provider.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/listgroups-dead-provider.json"),
    ),
    (
        "listgroups-downloading.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/listgroups-downloading.json"),
    ),
    (
        "listgroups-paused.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/listgroups-paused.json"),
    ),
    (
        "status-downloading.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/status-downloading.json"),
    ),
    (
        "status-paused.json",
        include_str!("../../cider-download/tests/fixtures/nzbget/status-paused.json"),
    ),
];

/// The SABnzbd reply captured as `file` (e.g. `"history-one-file.json"`).
///
/// # Panics
/// Panics when no SABnzbd capture is named `file`.
pub fn sabnzbd_capture(file: &str) -> Value {
    capture(&SABNZBD_CAPTURES, file)
}

/// The NZBGet reply captured as `file` (e.g. `"history-success.json"`).
///
/// # Panics
/// Panics when no NZBGet capture is named `file`.
pub fn nzbget_capture(file: &str) -> Value {
    capture(&NZBGET_CAPTURES, file)
}

// allow-reason: test-support fixture lookup; an unknown name or an unparseable capture is a harness defect with no fallback, documented in each caller's `# Panics`.
#[allow(clippy::expect_used, clippy::panic)]
fn capture(captures: &[(&str, &str)], file: &str) -> Value {
    let (_, text) = captures
        .iter()
        .find(|(name, _)| *name == file)
        .unwrap_or_else(|| panic!("no Usenet capture is named {file}"));
    serde_json::from_str(text).expect("a Usenet capture is JSON")
}

/// Start a newznab (Usenet) indexer mock whose every search returns one
/// release titled `release_title` in newznab `category`, whose `.nzb` the mock
/// serves as `nzb`.
///
/// Register it as a stored `newznab` indexer with url `<server.uri()>/api`.
pub async fn usenet_newznab_mock(
    release_title: &str,
    category: &str,
    nzb: &'static [u8],
) -> MockServer {
    let server = MockServer::start().await;
    let body = format!(
        r#"<?xml version="1.0"?><rss><channel>
            <item>
                <title>{release_title}</title>
                <enclosure url="{}{NZB_DOWNLOAD_PATH}" length="1500000000" type="application/x-nzb"/>
                <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
                <newznab:attr name="category" value="{category}"/>
            </item>
        </channel></rss>"#,
        server.uri(),
    );
    for op in NEWZNAB_SEARCH_OPS {
        Mock::given(method("GET"))
            .and(path(NEWZNAB_PATH))
            .and(query_param("t", op))
            .respond_with(ResponseTemplate::new(200).set_body_string(body.clone()))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(NZB_DOWNLOAD_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_raw(nzb, "application/x-nzb"))
        .mount(&server)
        .await;
    mount_caps(&server).await;
    server
}

/// Start a SABnzbd mock answering its queue with `queue` and its history with
/// `history` (whole replies, such as [`sabnzbd_capture`]s).
///
/// It holds the `cider` category and answers a delete as SABnzbd does for a job
/// no longer queued: the queue names nothing removed and the history accepts.
/// It answers only the key [`sabnzbd_client_row`] stores, and records only the
/// requests made to it, for [`sabnzbd_deletes`].
pub async fn sabnzbd_mock_serving(queue: Value, history: Value) -> MockServer {
    let server = MockServer::builder().start().await;
    mount_sabnzbd(
        &server,
        queue,
        ResponseTemplate::new(200).set_body_json(history),
    )
    .await;
    server
}

/// Start a SABnzbd mock standing in for the operator's Usenet client through a
/// grab.
///
/// The grab completes as the one-file movie job of `history-one-file.json`.
pub async fn sabnzbd_mock() -> MockServer {
    sabnzbd_mock_completing(sabnzbd_capture("history-one-file.json")).await
}

/// Start a SABnzbd mock whose grab completes as the one job of `completed`, a
/// whole history reply.
///
/// The job is listed from its upload until a history delete removes it.
pub async fn sabnzbd_mock_completing(completed: Value) -> MockServer {
    let server = MockServer::builder().start().await;
    let mut empty = completed.clone();
    empty["history"]["slots"] = json!([]);
    empty["history"]["noofslots"] = json!(0);
    let mut accepted = sabnzbd_capture("addfile-ok.json");
    accepted["nzo_ids"] = json!([completed["history"]["slots"][0]["nzo_id"]]);
    let uploaded = Arc::new(AtomicBool::new(false));
    let deleted = Arc::new(AtomicBool::new(false));

    let delete_seen = Arc::clone(&deleted);
    sabnzbd_get("history")
        .and(query_param("name", "delete"))
        .respond_with(move |_request: &Request| {
            delete_seen.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(sabnzbd_capture("history-delete.json"))
        })
        .with_priority(1)
        .mount(&server)
        .await;
    let upload_seen = Arc::clone(&uploaded);
    mount_sabnzbd(
        &server,
        sabnzbd_capture("queue-empty.json"),
        move |_request: &Request| {
            let reply = if upload_seen.load(Ordering::SeqCst) && !deleted.load(Ordering::SeqCst) {
                &completed
            } else {
                &empty
            };
            ResponseTemplate::new(200).set_body_json(reply)
        },
    )
    .await;
    Mock::given(method("POST"))
        .and(path(SABNZBD_API_PATH))
        .and(query_param("apikey", SABNZBD_API_KEY))
        .and(query_param("mode", "addfile"))
        .respond_with(move |_request: &Request| {
            uploaded.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(&accepted)
        })
        .mount(&server)
        .await;
    server
}

/// The enabled `sabnzbd` download-client row for the SABnzbd mock `server`.
///
/// It holds the key the mock answers to and maps the completed-downloads
/// directory the captures report to `complete_dir` on the host.
pub fn sabnzbd_client_row(server: &MockServer, complete_dir: &Path) -> NewDownloadClient {
    usenet_client_row(
        DownloadClientKind::Sabnzbd,
        server,
        (DownloadClientAuthKind::ApiKey, None, SABNZBD_API_KEY),
        (SABNZBD_COMPLETE_DIR, complete_dir),
    )
}

/// The enabled `nzbget` download-client row for the NZBGet mock `server`.
///
/// It holds the login the mock answers to and maps the `DestDir` the captures
/// report to `dest_dir` on the host.
pub fn nzbget_client_row(server: &MockServer, dest_dir: &Path) -> NewDownloadClient {
    usenet_client_row(
        DownloadClientKind::Nzbget,
        server,
        (
            DownloadClientAuthKind::Password,
            Some(NZBGET_USERNAME),
            NZBGET_PASSWORD,
        ),
        (NZBGET_DEST_DIR, dest_dir),
    )
}

fn usenet_client_row(
    kind: DownloadClientKind,
    server: &MockServer,
    (auth_kind, username, secret): (DownloadClientAuthKind, Option<&str>, &str),
    (remote, local): (&str, &Path),
) -> NewDownloadClient {
    NewDownloadClient {
        name: kind.as_str().to_owned(),
        kind,
        url: server.uri(),
        auth_kind,
        username: username.map(ToOwned::to_owned),
        password: Some(secret.to_owned()),
        path_mappings: vec![PathMappingPair {
            remote: remote.to_owned(),
            local: local.to_string_lossy().into_owned(),
        }],
        downloads_dir: None,
        enabled: true,
        created_at: 1,
    }
}

async fn mount_sabnzbd<R>(server: &MockServer, queue: Value, history: R)
where
    R: Respond + 'static,
{
    sabnzbd_get("queue")
        .and(query_param_is_missing("name"))
        .respond_with(ResponseTemplate::new(200).set_body_json(queue))
        .mount(server)
        .await;
    sabnzbd_get("history")
        .and(query_param_is_missing("name"))
        .respond_with(history)
        .mount(server)
        .await;
    for (mode, file) in [
        ("fullstatus", "fullstatus.json"),
        ("get_cats", "get-cats-with-cider.json"),
    ] {
        sabnzbd_get(mode)
            .respond_with(ResponseTemplate::new(200).set_body_json(sabnzbd_capture(file)))
            .mount(server)
            .await;
    }
    for (mode, file) in [
        ("queue", "queue-delete-absent.json"),
        ("history", "history-delete.json"),
    ] {
        sabnzbd_get(mode)
            .and(query_param("name", "delete"))
            .respond_with(ResponseTemplate::new(200).set_body_json(sabnzbd_capture(file)))
            .mount(server)
            .await;
    }
}

fn sabnzbd_get(mode: &str) -> MockBuilder {
    Mock::given(method("GET"))
        .and(path(SABNZBD_API_PATH))
        .and(query_param("apikey", SABNZBD_API_KEY))
        .and(query_param("mode", mode))
}

/// One delete a SABnzbd mock was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SabnzbdDelete {
    /// The list deleted from: `queue` or `history`.
    pub list: String,
    /// The job id deleted.
    pub job: String,
    /// Whether the job's files were to go with it (`del_files=1`).
    pub delete_files: bool,
}

/// Every delete `server` was asked for, in arrival order.
///
/// # Panics
/// Panics when request recording is off, which a SABnzbd mock never is.
// allow-reason: test-support assertion helper; recording is on by construction for a SABnzbd mock, so a `None` is an unrecoverable harness defect documented in `# Panics`.
#[allow(clippy::expect_used)]
pub async fn sabnzbd_deletes(server: &MockServer) -> Vec<SabnzbdDelete> {
    server
        .received_requests()
        .await
        .expect("request recording is on for a SABnzbd mock")
        .iter()
        .filter_map(|request| {
            let param = |key: &str| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.into_owned())
            };
            (param("name").as_deref() == Some("delete")).then(|| SabnzbdDelete {
                list: param("mode").unwrap_or_default(),
                job: param("value").unwrap_or_default(),
                delete_files: param("del_files").as_deref() == Some("1"),
            })
        })
        .collect()
}

/// Start an NZBGet mock answering `status`, `listgroups` and `history` with
/// `status`, `groups` and `history` (whole replies, such as
/// [`nzbget_capture`]s).
///
/// It answers its settings with the captured `config.json` and accepts every
/// job edit. It answers only the login [`nzbget_client_row`] stores, and
/// records only the requests made to it, for [`nzbget_edits`].
pub async fn nzbget_mock_serving(status: Value, groups: Value, history: Value) -> MockServer {
    let server = MockServer::builder().start().await;
    mount_nzbget(
        &server,
        status,
        groups,
        ResponseTemplate::new(200).set_body_json(history),
    )
    .await;
    server
}

/// Start an NZBGet mock standing in for the operator's Usenet client through a
/// grab.
///
/// Its history is empty until an NZB is appended, then holds the one-episode
/// job of `history-episode-success.json` completed into its `DestDir`, under
/// the job id the `append` is answered with. Its queue stays empty. Otherwise
/// as [`nzbget_mock_serving`].
pub async fn nzbget_mock() -> MockServer {
    let server = MockServer::builder().start().await;
    let completed = nzbget_capture("history-episode-success.json");
    let mut empty = completed.clone();
    empty["result"] = json!([]);
    let mut no_groups = nzbget_capture("listgroups-paused.json");
    no_groups["result"] = json!([]);
    let appended = Arc::new(AtomicBool::new(false));

    let append_seen = Arc::clone(&appended);
    mount_nzbget(
        &server,
        nzbget_capture("status-downloading.json"),
        no_groups,
        move |_request: &Request| {
            let reply = if append_seen.load(Ordering::SeqCst) {
                &completed
            } else {
                &empty
            };
            ResponseTemplate::new(200).set_body_json(reply)
        },
    )
    .await;
    let accepted = nzbget_capture("append-ok.json");
    nzbget_call("append")
        .respond_with(move |_request: &Request| {
            appended.store(true, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(&accepted)
        })
        .mount(&server)
        .await;
    server
}

async fn mount_nzbget<R>(server: &MockServer, status: Value, groups: Value, history: R)
where
    R: Respond + 'static,
{
    let config = nzbget_capture("config.json");
    // NZBGet answers an accepted edit with `true` in the captures' envelope.
    let mut edited = config.clone();
    edited["result"] = json!(true);
    for (rpc, reply) in [
        ("status", status),
        ("listgroups", groups),
        ("config", config),
        ("editqueue", edited),
    ] {
        nzbget_call(rpc)
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .mount(server)
            .await;
    }
    nzbget_call("history")
        .respond_with(history)
        .mount(server)
        .await;
}

fn nzbget_call(rpc: &str) -> MockBuilder {
    Mock::given(method("POST"))
        .and(path(NZBGET_RPC_PATH))
        .and(basic_auth(NZBGET_USERNAME, NZBGET_PASSWORD))
        .and(body_partial_json(json!({ "method": rpc })))
}

/// One job edit an NZBGet mock was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NzbgetEdit {
    /// The edit command, e.g. `HistoryDelete`.
    pub command: String,
    /// The job ids it names.
    pub jobs: Vec<u64>,
}

/// Every job edit `server` was asked for, in arrival order.
///
/// # Panics
/// Panics when request recording is off, which an NZBGet mock never is.
// allow-reason: test-support assertion helper; recording is on by construction for an NZBGet mock, so a `None` is an unrecoverable harness defect documented in `# Panics`.
#[allow(clippy::expect_used)]
pub async fn nzbget_edits(server: &MockServer) -> Vec<NzbgetEdit> {
    server
        .received_requests()
        .await
        .expect("request recording is on for an NZBGet mock")
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .filter(|call| call["method"] == "editqueue")
        .map(|call| NzbgetEdit {
            command: call["params"][0].as_str().unwrap_or_default().to_owned(),
            jobs: call["params"][2]
                .as_array()
                .map(|jobs| jobs.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default(),
        })
        .collect()
}
