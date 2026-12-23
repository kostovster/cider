#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::{
    ClaimedGrab, LoopClaim, MediaType, UNMATCHED_SAMPLE_PER_TICK, UnmatchedSampler,
    VIDEO_TRANSPORTS, enabled_download_clients, loop_claim, map_push_error, map_search_error,
    parked_complete, run_detached, sanitize_release_title,
};

use cider_common::log_capture::LogCapture;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::{
    DownloadClient, DownloadClientAuthKind, DownloadClientId, DownloadClientKind, DownloadHandle,
    QueueItem, QueueState, ReleaseUrl, ReleaseUrlKind,
};
use cider_import::ImportError;
use cider_indexers::IndexerError;
use cider_search::{
    ClientRouter, PushError, RoutedClient, SearchServiceError, StoredClients,
    unserviceable_release_message,
};
use cider_storage::test_util::{self, TestStorage, seed_title, storage};
use cider_storage::{GrabRecord, GrabTarget, NewDownloadClient, NewGrab, Storage};
use std::borrow::Cow;
use std::error::Error;
use std::sync::mpsc::{self, Receiver as ReleaseReceiver, Sender as ReleaseSender};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot::{self, Receiver as ArrivalReceiver, Sender as ArrivalSender};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

// Pinned because it is what the operator reads in the 400 and on the client's row.
const PRIVATE_HOST_REASON: &str = "download-client url host must not be a loopback or private \
                                       address unless Allow local-network addresses is turned \
                                       on in Settings → Network";

// Link-local: refused whatever the operator's opt-in says.
pub const ALWAYS_BLOCKED_CLIENT_URL: &str = "http://169.254.169.254:8080";

pub struct ListedClient {
    pub id: i64,
    pub kind: DownloadClientKind,
    pub client: Arc<dyn DownloadClient>,
}

// A router over clients a test built, lowest id first.
pub struct ClientList(pub Vec<ListedClient>);

impl ClientList {
    pub fn qbittorrent<C>(id: i64, client: C) -> Self
    where
        C: DownloadClient + 'static,
    {
        Self::one(id, DownloadClientKind::Qbittorrent, client)
    }

    pub fn one<C>(id: i64, kind: DownloadClientKind, client: C) -> Self
    where
        C: DownloadClient + 'static,
    {
        Self(vec![ListedClient {
            id,
            kind,
            client: Arc::new(client),
        }])
    }
}

#[async_trait::async_trait]
impl ClientRouter for ClientList {
    async fn route(&self, release_url: &ReleaseUrl) -> Result<RoutedClient, SearchServiceError> {
        if self.0.is_empty() {
            return Err(SearchServiceError::NoDownloadClient);
        }
        self.0
            .iter()
            .find(|client| client.kind.accepts_kind(ReleaseUrlKind::from(release_url)))
            .map(|chosen| RoutedClient {
                id: chosen.id,
                client: Arc::clone(&chosen.client),
            })
            .ok_or_else(|| {
                SearchServiceError::NoCapableClient(unserviceable_release_message(release_url))
            })
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, SearchServiceError> {
        Ok(self.0.iter().any(|client| client.kind.accepts_kind(kind)))
    }
}

pub struct HeldResponse {
    template: ResponseTemplate,
    arrived: Mutex<Option<ArrivalSender<()>>>,
    release: Mutex<ReleaseReceiver<()>>,
}

// `arrived` fires when the held request comes in; it is answered once
// `release` is sent or dropped.
pub struct Held {
    pub response: HeldResponse,
    pub arrived: ArrivalReceiver<()>,
    pub release: ReleaseSender<()>,
}

impl Respond for HeldResponse {
    // Blocks the mock server's own thread, never the test's runtime.
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let arrived = self.arrived.lock().unwrap().take();
        if let Some(arrived) = arrived {
            let _ = arrived.send(());
        }
        let _ = self.release.lock().unwrap().recv();
        self.template.clone()
    }
}

#[test]
fn the_video_import_loops_take_every_client_kind_but_soulseek() {
    let kinds = [
        DownloadClientKind::Qbittorrent,
        DownloadClientKind::Soulseek,
        DownloadClientKind::Sabnzbd,
        DownloadClientKind::Nzbget,
    ];

    let taken: Vec<(DownloadClientKind, bool)> = kinds
        .into_iter()
        .map(|kind| (kind, kind.accepts_any(&VIDEO_TRANSPORTS)))
        .collect();

    assert_eq!(
        vec![
            (DownloadClientKind::Qbittorrent, true),
            (DownloadClientKind::Soulseek, false),
            (DownloadClientKind::Sabnzbd, true),
            (DownloadClientKind::Nzbget, true),
        ],
        taken,
        "a torrent or Usenet client carries movies and episodes; a Soulseek client carries neither",
    );
}

#[test]
fn sanitize_release_title_neutralizes_control_characters() {
    // An indexer-supplied title is untrusted: an embedded newline could forge
    // a whole fake log record and an ESC sequence could drive an operator's
    // terminal. Every ASCII control character becomes a space.
    assert_eq!(
        "Evil.Release FORGED level=INFO msg=owned  [31mred",
        sanitize_release_title("Evil.Release\nFORGED level=INFO msg=owned\r\x1b[31mred"),
    );
}

#[test]
fn sanitize_release_title_passes_a_clean_title_through() {
    assert_eq!(
        "The.Matrix.1999.1080p.WEB-DL.x264-FLUX",
        sanitize_release_title("The.Matrix.1999.1080p.WEB-DL.x264-FLUX"),
    );
}

#[test]
fn sanitize_release_title_neutralizes_line_breaks_and_bidi_controls() {
    for breaker in [
        '\u{7f}', '\u{80}', '\u{85}', '\u{9b}', '\u{9f}', '\u{2028}', '\u{2029}', '\u{61c}',
        '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}',
        '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ] {
        assert_eq!(
            "Evil.Release FORGED",
            sanitize_release_title(&format!("Evil.Release{breaker}FORGED")),
            "U+{:04X} becomes a space",
            u32::from(breaker),
        );
    }
}

#[test]
fn sanitize_release_title_keeps_ordinary_non_ascii_titles_borrowed() {
    for title in [
        "Am\u{e9}lie.2001.1080p.BluRay.x264-N\u{d6}RDiC",
        "\u{5343}\u{3068}\u{5343}\u{5c0b}\u{306e}\u{795e}\u{96a0}\u{3057}.2001.1080p",
        "Coco.2017.\u{1f3ac}.2160p",
        "Family.\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}.2024",
        "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}.2020",
    ] {
        assert!(
            matches!(
                sanitize_release_title(title),
                Cow::Borrowed(kept) if kept == title
            ),
            "{title:?} passes through borrowed and unchanged",
        );
    }
}

#[test]
fn sanitize_release_title_keeps_the_neighbours_of_the_replaced_ranges() {
    for neighbour in [
        '\u{7e}', '\u{a0}', '\u{a1}', '\u{61b}', '\u{61d}', '\u{200b}', '\u{200c}', '\u{200d}',
        '\u{2010}', '\u{2027}', '\u{202f}', '\u{2065}', '\u{206a}', '\u{feff}',
    ] {
        let title = format!("Release{neighbour}Title");
        assert_eq!(
            title,
            sanitize_release_title(&title),
            "U+{:04X} passes through",
            u32::from(neighbour),
        );
    }
}

fn queue_item(name: &str, progress: f32, state: QueueState) -> QueueItem {
    QueueItem {
        handle: DownloadHandle {
            client_id: DownloadClientId::new(1),
            external_id: name.to_owned(),
        },
        name: name.to_owned(),
        client: "fake".to_owned(),
        category: "movies".to_owned(),
        progress,
        state,
        size_bytes: 0,
        downloaded_bytes: 0,
        speed_bytes_per_sec: 0,
        eta: None,
        save_path: std::path::PathBuf::new(),
        content_path: std::path::PathBuf::new(),
    }
}

#[test]
fn parked_complete_flags_parked_states_but_exempts_relocating() {
    // The observability guard must surface a byte-complete torrent parked in a
    // state the import loops skip (the queuedUP defect class + future variants),
    // while ignoring a still-downloading item, a healthily-completed one, and —
    // crucially — a `moving` torrent. `Relocating` is byte-complete outside
    // `Completed` by design; it imports once the move settles, so flagging it
    // would spam the diagnostic every tick. It must be exempt.
    let items = vec![
        queue_item("done-seeding", 1.0, QueueState::Completed),
        queue_item("parked-paused", 1.0, QueueState::Paused),
        queue_item("still-downloading", 0.5, QueueState::Downloading),
        queue_item("relocating", 1.0, QueueState::Relocating),
    ];
    let flagged: Vec<&str> = parked_complete(&items)
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(vec!["parked-paused"], flagged);
}

#[test]
fn unmatched_sampler_grants_exactly_the_per_tick_budget() {
    // The bounded sampler backs the "seen but unmatched" diagnostics: a
    // tick may observe hundreds of drops but must log at most a fixed sample,
    // while the tick-complete count stays unbounded. Assert the slot budget is
    // granted exactly `UNMATCHED_SAMPLE_PER_TICK` times, then falls silent.
    let sampler = UnmatchedSampler::new();
    let mut granted = 0_usize;
    for _ in 0..(UNMATCHED_SAMPLE_PER_TICK + 3) {
        if sampler.take_sample_slot() {
            granted += 1;
        }
    }
    assert_eq!(
        UNMATCHED_SAMPLE_PER_TICK, granted,
        "the sampler grants exactly the per-tick budget and no more",
    );
}

fn new_client(name: &str, url: &str) -> NewDownloadClient {
    test_util::new_download_client(name, DownloadClientKind::Qbittorrent, url)
}

#[tokio::test]
async fn the_multi_client_set_skips_a_blocked_row_and_still_routes_the_permitted_one() {
    // Load-bearing asymmetry: the routing set keeps the fan-out's
    // one-bad-row-never-aborts posture, so a second healthy client still
    // serves grabs while the blocked one is dropped.
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .download_clients()
        .create(&new_client("local qbit", "http://192.168.1.10:8080"))
        .await
        .expect("create blocked client");
    storage
        .download_clients()
        .create(&new_client("hosted qbit", "https://qbit.example"))
        .await
        .expect("create permitted client");

    let built = enabled_download_clients(
        &storage,
        &cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    )
    .await
    .expect("the set builds despite one blocked row");

    let names: Vec<i64> = built.iter().map(|enabled| enabled.id).collect();
    assert_eq!(
        vec![2],
        names,
        "only the permitted row routes; the blocked one is skipped, not fatal",
    );
    storage.close().await;
}

fn client_row(name: &str, kind: DownloadClientKind, url: &str, enabled: bool) -> NewDownloadClient {
    let soulseek = matches!(kind, DownloadClientKind::Soulseek);
    NewDownloadClient {
        auth_kind: if soulseek {
            DownloadClientAuthKind::ApiKey
        } else {
            DownloadClientAuthKind::Subnet
        },
        password: soulseek.then(|| "slskd-key".to_owned()),
        downloads_dir: soulseek.then(|| "/downloads".to_owned()),
        enabled,
        ..test_util::new_download_client(name, kind, url)
    }
}

// The URL a Soulseek client row is stored at; no test dials it.
pub const SOULSEEK_URL: &str = "http://127.0.0.1:5030";

pub async fn seed_client(storage: &Storage, kind: DownloadClientKind, url: &str) -> i64 {
    storage
        .download_clients()
        .create(&client_row(&format!("{kind} client"), kind, url, true))
        .await
        .expect("create client")
        .id
}

pub async fn recorded_clients(storage: &Storage) -> Vec<i64> {
    storage
        .grab_history()
        .list()
        .await
        .expect("grab history")
        .iter()
        .map(|grab| grab.download_client)
        .collect()
}

pub async fn qbit_adds(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/add")
        .count()
}

pub fn held_response(template: ResponseTemplate) -> Held {
    let (arrived_tx, arrived) = oneshot::channel();
    let (release, release_rx) = mpsc::channel();
    Held {
        response: HeldResponse {
            template,
            arrived: Mutex::new(Some(arrived_tx)),
            release: Mutex::new(release_rx),
        },
        arrived,
        release,
    }
}

// Store `rows` in order, so the first is client 1.
async fn store(storage: &Storage, rows: &[NewDownloadClient]) {
    for row in rows {
        storage
            .download_clients()
            .create(row)
            .await
            .expect("create client");
    }
}

fn magnet() -> ReleaseUrl {
    ReleaseUrl::Magnet("magnet:?xt=urn:btih:abc".to_owned())
}

#[tokio::test]
async fn the_router_takes_the_lowest_id_client_whose_kind_accepts_the_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[
            client_row("slskd", DownloadClientKind::Soulseek, SOULSEEK_URL, true),
            client_row(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8080",
                true,
            ),
            client_row(
                "second qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8081",
                true,
            ),
        ],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    );

    let chosen = router.route(&magnet()).await.expect("a client accepts it");

    assert_eq!(2, chosen.id, "the lowest-id qBittorrent takes the magnet");
    storage.close().await;
}

async fn qbittorrent_needing_a_login() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(body_string_contains("username="))
        .and(body_string_contains("password="))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=cider-session; HttpOnly; path=/")
                .set_body_string("Ok."),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("cookie") {
                ResponseTemplate::new(200).set_body_json(serde_json::json!([]))
            } else {
                ResponseTemplate::new(403)
            }
        })
        .mount(&server)
        .await;
    server
}

async fn qbit_logins(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| request.url.path() == "/api/v2/auth/login")
        .count()
}

#[tokio::test]
async fn routers_share_one_client_and_so_one_qbittorrent_login() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = qbittorrent_needing_a_login().await;
    store(
        &storage,
        &[NewDownloadClient {
            auth_kind: DownloadClientAuthKind::Password,
            username: Some("admin".to_owned()),
            password: Some("secret".to_owned()),
            ..client_row("qbit", DownloadClientKind::Qbittorrent, &server.uri(), true)
        }],
    )
    .await;

    let clients = cider_search::AdapterCache::with_policy(EgressPolicy::new(true));
    for _tick in 0..2 {
        let chosen = StoredClients::new(storage.clone(), clients.clone())
            .route(&magnet())
            .await
            .expect("routed");
        chosen.client.queue().await.expect("the queue reads");
    }

    assert_eq!(
        1,
        qbit_logins(&server).await,
        "the second router reuses the first one's signed-in client"
    );
    storage.close().await;
}

#[tokio::test]
async fn the_router_refuses_a_release_no_enabled_kind_accepts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[client_row(
            "slskd",
            DownloadClientKind::Soulseek,
            SOULSEEK_URL,
            true,
        )],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    );

    let Err(err) = router.route(&magnet()).await.map_err(map_search_error) else {
        panic!("a Soulseek client cannot take a magnet");
    };

    assert!(
        matches!(&err, ImportError::NoCapableClient { detail }
            if *detail == cider_search::unserviceable_release_message(&magnet())
                && detail.contains("qBittorrent")),
        "the refusal names the client the release needs, got {err:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_router_passes_over_an_egress_blocked_row_to_the_next_capable_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[
            client_row(
                "local qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
                true,
            ),
            client_row(
                "hosted qbit",
                DownloadClientKind::Qbittorrent,
                "https://qbit.example",
                true,
            ),
        ],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    );

    let chosen = router.route(&magnet()).await.map(|chosen| chosen.id);

    assert_eq!(
        Ok(2),
        chosen.map_err(|err| err.to_string()),
        "the hosted qBittorrent takes the magnet the blocked local one cannot",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_router_builds_only_the_chosen_record_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[
            client_row(
                "broken slskd",
                DownloadClientKind::Soulseek,
                "not a url",
                true,
            ),
            client_row(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8080",
                true,
            ),
        ],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    );

    let first = router.route(&magnet()).await.expect("the first route");
    let second = router.route(&magnet()).await.expect("the second route");

    assert_eq!(
        (2, 2),
        (first.id, second.id),
        "both routes choose the qBittorrent row, past the broken Soulseek one",
    );
    assert!(
        std::sync::Arc::ptr_eq(&first.client, &second.client),
        "a second route reuses the client the first one built",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_router_skips_a_disabled_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[
            client_row(
                "off qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8080",
                false,
            ),
            client_row(
                "on qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8081",
                true,
            ),
        ],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    );

    let chosen = router.route(&magnet()).await.expect("a client accepts it");

    assert_eq!(2, chosen.id, "the disabled row is never chosen");
    storage.close().await;
}

#[tokio::test]
async fn the_opt_in_lets_the_router_build_a_loopback_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[new_client("local qbit", "http://127.0.0.1:8082")],
    )
    .await;
    let router = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    );

    router
        .route(&magnet())
        .await
        .expect("an opted-in loopback client still builds");
    storage.close().await;
}

#[tokio::test]
async fn a_blocked_row_leaves_no_client_only_when_nothing_else_routes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[client_row(
            "local qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.168.1.10:8080",
            true,
        )],
    )
    .await;
    let alone = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    );
    assert_eq!(
        Some(PRIVATE_HOST_REASON.to_owned()),
        alone
            .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
            .await
            .expect("the rows read"),
        "the only client is blocked: nothing is left to route to",
    );

    store(
        &storage,
        &[client_row(
            "hosted qbit",
            DownloadClientKind::Qbittorrent,
            "https://qbit.example",
            true,
        )],
    )
    .await;
    let beside = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    );
    assert_eq!(
        None,
        beside
            .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
            .await
            .expect("the rows read"),
        "a permitted client is still routable",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_permitted_client_that_takes_no_movie_or_episode_release_leaves_none_to_route_to() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[
            client_row(
                "local qbit",
                DownloadClientKind::Qbittorrent,
                "http://192.168.1.10:8080",
                true,
            ),
            client_row(
                "hosted slskd",
                DownloadClientKind::Soulseek,
                "https://slskd.example",
                true,
            ),
        ],
    )
    .await;

    let refusal = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    )
    .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
    .await
    .expect("the rows read");

    assert_eq!(
        Some(PRIVATE_HOST_REASON.to_owned()),
        refusal,
        "a permitted Soulseek client leaves a movie or an episode nowhere to go, so the \
             blocked qBittorrent's refusal is the answer",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_blocked_client_that_takes_no_movie_or_episode_release_is_no_refusal() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store(
        &storage,
        &[client_row(
            "local slskd",
            DownloadClientKind::Soulseek,
            "http://192.168.1.11:5030",
            true,
        )],
    )
    .await;

    let refusal = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(false)),
    )
    .egress_block_leaving_no_client(&VIDEO_TRANSPORTS)
    .await
    .expect("the rows read");

    assert_eq!(
        None, refusal,
        "a blocked Soulseek client is no reason to refuse a movie or an episode",
    );
    storage.close().await;
}

async fn seed_grab(
    storage: &Storage,
    handle: &str,
    status: GrabStatus,
    media_target: Option<GrabTarget>,
) {
    if let Some(target) = media_target {
        seed_title(storage, target).await;
    }
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.to_owned()),
            media_target,
            status,
            ..test_util::new_grab(&format!("rid-{handle}"), "Series.S01.1080p", 100)
        })
        .await
        .expect("insert grab");
}

const SERIES_TARGET: GrabTarget = GrabTarget {
    kind: GrabTargetKind::Series,
    id: 7,
};

#[tokio::test]
async fn loop_claim_reads_an_already_terminal_typed_grab_as_terminal() {
    // The claim read only the grab's media target, never its status, so
    // a grab already retired as `failed` — whose torrent keeps seeding, and so
    // keeps reappearing as a completed queue item — was re-classified and
    // re-retired on every 15s tick, spraying one junk failure-history row per
    // covered child per tick and holding the re-search damper open forever.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_grab(
        &storage,
        "hash-failed",
        GrabStatus::Failed,
        Some(SERIES_TARGET),
    )
    .await;
    seed_grab(
        &storage,
        "hash-imported",
        GrabStatus::Imported,
        Some(SERIES_TARGET),
    )
    .await;

    for (handle, why) in [
        (
            "hash-failed",
            "a retired grab's disposition is already decided",
        ),
        (
            "hash-imported",
            "an already-imported grab's disposition is already decided",
        ),
    ] {
        assert_eq!(
            LoopClaim::Terminal(Box::new(ClaimedGrab {
                target_id: 7,
                record: newest_grab(&storage, handle).await,
            })),
            loop_claim(&storage, 1, handle, MediaType::Tv).await,
            "{why}, and the claim carries the row it read",
        );
    }
    storage.close().await;
}

async fn newest_grab(storage: &Storage, handle: &str) -> GrabRecord {
    storage
        .grab_history()
        .by_client_handle(1, handle)
        .await
        .expect("the grab reads")
        .expect("the grab row")
}

// Each import loop's claim on the download `handle`, movies then TV then music.
async fn claims_of_every_loop(storage: &Storage, handle: &str) -> [LoopClaim; 3] {
    [
        loop_claim(storage, 1, handle, MediaType::Movies).await,
        loop_claim(storage, 1, handle, MediaType::Tv).await,
        loop_claim(storage, 1, handle, MediaType::Music).await,
    ]
}

#[tokio::test]
async fn loop_claim_skips_a_failed_grab_with_no_typed_target() {
    // A title delete (and migration 0078) retires and detaches every grab of
    // the title. A detached grab's torrent can still sit Completed on the
    // client; read as untargeted it was claimed by every loop each tick and
    // title-matched into whichever library title now fits it.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_grab(&storage, "hash-detached-failed", GrabStatus::Failed, None).await;

    assert_eq!(
        [LoopClaim::Skip, LoopClaim::Skip, LoopClaim::Skip],
        claims_of_every_loop(&storage, "hash-detached-failed").await,
        "no loop claims a retired grab that has no typed target",
    );
    storage.close().await;
}

#[tokio::test]
async fn loop_claim_skips_an_imported_grab_with_no_typed_target() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_grab(
        &storage,
        "hash-detached-imported",
        GrabStatus::Imported,
        None,
    )
    .await;

    assert_eq!(
        [LoopClaim::Skip, LoopClaim::Skip, LoopClaim::Skip],
        claims_of_every_loop(&storage, "hash-detached-imported").await,
        "no loop claims an already-imported grab that has no typed target",
    );
    storage.close().await;
}

#[tokio::test]
async fn loop_claim_still_claims_an_open_typed_grab_and_the_untargeted_paths() {
    // The terminal gate must narrow ONLY the terminal cases. An open typed
    // grab still claims with its target id, a download with no grab row is
    // still claimed untargeted by every loop, and an OPEN grab with no typed
    // target keeps falling back to the per-loop title match, since no loop
    // owns it by target.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_grab(
        &storage,
        "hash-open",
        GrabStatus::Grabbed,
        Some(SERIES_TARGET),
    )
    .await;
    seed_grab(&storage, "hash-untargeted", GrabStatus::Grabbed, None).await;
    seed_grab(
        &storage,
        "hash-movie",
        GrabStatus::Grabbed,
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 3,
        }),
    )
    .await;

    assert_eq!(
        LoopClaim::Claim(Box::new(ClaimedGrab {
            target_id: 7,
            record: newest_grab(&storage, "hash-open").await,
        })),
        loop_claim(&storage, 1, "hash-open", MediaType::Tv).await,
        "an open series grab claims with its target id and the row the claim read",
    );
    assert_eq!(
        LoopClaim::Untargeted(Some(Box::new(
            newest_grab(&storage, "hash-untargeted").await
        ))),
        loop_claim(&storage, 1, "hash-untargeted", MediaType::Tv).await,
        "an open untargeted grab keeps the per-loop title-match fallback, with the row it read",
    );
    assert_eq!(
        LoopClaim::Untargeted(None),
        loop_claim(&storage, 1, "hash-none", MediaType::Tv).await,
        "a download with no grab row is claimed untargeted",
    );
    assert_eq!(
        LoopClaim::Skip,
        loop_claim(&storage, 1, "hash-movie", MediaType::Tv).await,
        "another media type's grab is still another loop's to process",
    );
    storage.close().await;
}

// The router timeout drops a search-missing request wherever it is; a grab
// it already started must still reach its end, not stop between the
// enqueue and its records.
#[tokio::test]
async fn a_detached_grab_runs_to_its_end_after_its_caller_is_dropped() {
    let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
    let (finished, finished_rx) = tokio::sync::oneshot::channel::<()>();
    let caller = run_detached(async move {
        proceed_rx.await.expect("the test lets the grab proceed");
        finished.send(()).expect("the test awaits the grab's end");
        Ok(())
    });

    let cut = tokio::time::timeout(std::time::Duration::ZERO, caller).await;

    assert!(cut.is_err(), "the caller is dropped while the grab waits");
    proceed
        .send(())
        .expect("the grab outlives its dropped caller");
    finished_rx
        .await
        .expect("the grab runs to its end after its caller was dropped");
}

#[tokio::test]
async fn a_detached_grab_hands_its_outcome_to_its_caller() {
    let outcome = run_detached(async { Err(ImportError::ProviderRateLimited) }).await;

    assert!(
        matches!(outcome, Err(ImportError::ProviderRateLimited)),
        "the grab's error is its caller's: {outcome:?}",
    );
}

fn panicking_grab() -> Result<(), ImportError> {
    panic!("MARK_detached_grab_panicked")
}

#[tokio::test]
async fn a_panic_in_a_detached_grab_resumes_in_its_caller() {
    let caller = tokio::spawn(run_detached(async { panicking_grab() }));

    let joined = caller
        .await
        .expect_err("the grab's panic reaches its caller");

    assert_eq!(
        Some(&"MARK_detached_grab_panicked"),
        joined.into_panic().downcast_ref::<&str>(),
        "the caller panics with the grab's own payload",
    );
}

fn failed_grab(marker: &str) -> ImportError {
    ImportError::InvalidReference {
        kind: "release_url",
        detail: marker.to_owned(),
    }
}

pub fn capture() -> &'static LogCapture {
    LogCapture::global(&cider_common::tracing::default_filter_directives(
        "ciderd",
        &[],
    ))
}

// Once the router timeout dropped the request, nobody is left to log the
// grab's error or record the failure, so the grab's own task logs it. The
// single-threaded runtime runs the grab's task only while this test awaits,
// so each step below lands in the order written.
#[tokio::test(flavor = "current_thread")]
async fn a_detached_grab_that_fails_after_its_caller_is_dropped_logs_its_error() {
    const MARKER: &str = "MARK_detached_grab_failed_after_its_caller";
    let capture = capture();
    let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
    let (failing, failing_rx) = tokio::sync::oneshot::channel::<()>();
    let caller = run_detached(async move {
        proceed_rx.await.expect("the test lets the grab proceed");
        failing
            .send(())
            .expect("the test awaits the grab's failure");
        Err(failed_grab(MARKER))
    });

    let cut = tokio::time::timeout(std::time::Duration::ZERO, caller).await;
    assert!(cut.is_err(), "the caller is dropped while the grab waits");
    proceed
        .send(())
        .expect("the grab outlives its dropped caller");
    failing_rx.await.expect("the grab fails");

    assert!(
        capture.has_line_with(&["WARN", "its failure is not recorded", MARKER]),
        "the failure nobody waits for is logged at warn with its error",
    );
}

// The grab can fail after the router timeout fired but before the dropped
// caller took the error: dropping the caller then logs it.
#[tokio::test(flavor = "current_thread")]
async fn a_detached_grab_failure_its_dropped_caller_never_took_is_logged() {
    const MARKER: &str = "MARK_detached_grab_failure_never_taken";
    let capture = capture();
    let (proceed, proceed_rx) = tokio::sync::oneshot::channel::<()>();
    let (failing, failing_rx) = tokio::sync::oneshot::channel::<()>();
    let mut caller = Box::pin(run_detached(async move {
        proceed_rx.await.expect("the test lets the grab proceed");
        failing
            .send(())
            .expect("the test awaits the grab's failure");
        Err(failed_grab(MARKER))
    }));

    let cut = tokio::time::timeout(std::time::Duration::ZERO, &mut caller).await;
    assert!(cut.is_err(), "the caller waits while the grab waits");
    proceed.send(()).expect("the grab is still running");
    failing_rx.await.expect("the grab fails");
    assert!(
        !capture.has_line_with(&[MARKER]),
        "a failure its caller may still take is not logged",
    );
    drop(caller);

    assert!(
        capture.has_line_with(&["WARN", "its failure is not recorded", MARKER]),
        "the failure the dropped caller never took is logged at warn with its error",
    );
}

// Every grab refuses a link outside the grab schemes before it is fetched,
// as a bad release reference.
#[test]
fn a_link_no_grab_takes_is_a_bad_release_reference() {
    for link in ["ftp://evil.example/payload", "file:///etc/passwd"] {
        let refused = cider_search::parse_release_url(link).expect_err("not a scheme cider grabs");
        let err = map_push_error(PushError::Link(refused));
        assert!(
            matches!(
                &err,
                ImportError::InvalidReference {
                    kind: "release_url",
                    ..
                }
            ),
            "{link} is a bad release reference, got {err:?}",
        );
    }
}

// A download client the connect-time egress guard refused is the operator's
// configuration: the grab must surface as an egress block, which the
// acquisition engine exempts from the failure backoff, not as a failed grab.
#[test]
fn a_grab_the_connect_time_guard_refuses_is_egress_blocked() {
    let err = map_push_error(PushError::Push(SearchServiceError::from(
        cider_download::DownloadError::Unreachable {
            source: cider_http::Error::EgressRefused(cider_http::test_util::egress_refused(
                "download-client url: private",
            )),
        },
    )));
    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail == "download-client url: private"),
        "a guard-refused grab is an egress block, got {err:?}",
    );
}

#[test]
fn a_kept_download_and_a_missing_client_are_told_from_a_client_s_refusal() {
    let mapped = [
        SearchServiceError::StillGrabbed,
        SearchServiceError::NoDownloadClient,
    ]
    .map(map_search_error);

    assert!(
        matches!(
            mapped,
            [ImportError::StillGrabbed, ImportError::NoDownloadClient]
        ),
        "each cause keeps its own variant, got {mapped:?}",
    );
}

#[test]
fn an_indexer_build_error_keeps_its_cause_through_the_import_error() {
    let err = map_search_error(SearchServiceError::IndexerBuild(IndexerError::AuthFailed {
        reason: "refused".to_owned(),
    }));
    assert_eq!(
        "download client: download client error: invalid request: indexer auth failed: refused",
        err.to_string(),
        "the configuration error renders as it did as a string",
    );
    let ImportError::Download(download) = &err else {
        panic!("a build error is a download-layer error, got {err:?}");
    };
    let cause = Error::source(download)
        .and_then(Error::source)
        .and_then(|source| source.downcast_ref::<IndexerError>());
    assert!(
        matches!(cause, Some(IndexerError::AuthFailed { reason }) if reason == "refused"),
        "the chain reaches the indexer's own error, got {cause:?}",
    );
}
