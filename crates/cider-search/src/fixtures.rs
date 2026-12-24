//! The stored rows, mocked daemons and release files the tests of several
//! modules share.

use std::collections::BTreeSet;
use std::time::Duration;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    Artist, DownloadClientAuthKind, DownloadClientKind, MediaType, QualityProfile, QualityTier,
    ReleaseType, SoulseekMatch, TrackerKind,
};
use cider_indexers::IndexerCategory;
use cider_storage::test_util::{self, Placement};
use cider_storage::{
    IndexerSearchOutcome, NewDownloadClient, NewIndexer, SearchDial, SearchOutcomeKind, Storage,
};
use cider_test_support::mocks::{self, FeedItem};
use jiff::Timestamp;
use wiremock::matchers::{body_string_contains, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::album_match::{Credit, ExpectedAlbum, SoulseekQuery};
use crate::service::{GrabAck, GrabRelease, IndexerFailureView, SearchService};

pub const QBIT_HASH: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
pub const SLSKD_BATCHES: &str = "/api/v0/transfers/downloads/batches";
// The key a Usenet indexer embeds in its NZB links, which no download client may ever receive.
pub const INDEXER_KEY: &str = "indexer-secret-key-0123";
// The grab path must fetch these and hand them to qBittorrent as a multipart file part.
pub const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name4:Filee";
// The magnet URI Prowlarr's download link for a magnet-only tracker's release redirects to.
pub const REDIRECT_MAGNET: &str = "magnet:?xt=urn:btih:c9e15763f722f23e98a29decdfae341b98d53056&dn=The.Matrix.1999.1080p.WEB-DL-FLUX&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce";
pub const NZB_BYTES: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p@example.invalid" date="1700000000" subject="Movie [1/1]"><groups><group>alt.binaries.test</group></groups><segments><segment bytes="4400" number="1">a@news.test</segment></segments></file></nzb>"#;
pub const SLSKD_WINDOW_SEARCHES: usize = 30;

// Every fixture points at a wiremock server on `127.0.0.1`, which the fail-closed default policy refuses.
pub fn dialling_cache() -> crate::AdapterCache {
    crate::AdapterCache::with_policy(EgressPolicy::new(true))
}

pub fn some_album() -> SoulseekQuery {
    SoulseekQuery::of("some", "album")
}

pub fn someone() -> Credit {
    credited("some")
}

pub fn credited(name: &str) -> Credit {
    Credit::of(&Artist {
        id: 1,
        mb_id: None,
        name: name.to_owned(),
        sort_name: name.to_owned(),
        country: None,
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: Timestamp::UNIX_EPOCH,
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    })
}

pub fn profile() -> QualityProfile {
    test_util::quality_profile(
        "all",
        MediaType::Movies,
        &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
        QualityTier::WebDl1080p,
    )
}

// A newznab search mock that returns one HD-movie release, with a call expectation the caller pins (`Some(n)` → exactly `n`).
pub async fn newznab_search_mock(expect: Option<u64>) -> MockServer {
    let server = MockServer::start().await;
    let body = mocks::feed(&[FeedItem {
        length: 1000,
        seeders: Some(42),
        ..mocks::torznab_item(
            "The.Matrix.1999.1080p.WEB-DL-FLUX",
            "magnet:?xt=urn:btih:deadbeef",
            2040,
        )
    }]);
    let mut mock = Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body));
    if let Some(times) = expect {
        mock = mock.expect(times);
    }
    mock.mount(&server).await;
    server
}

pub async fn create_indexer_in(storage: &Storage, name: &str, url: String, category: u16) -> i64 {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Torznab,
            &url,
            &[category],
        ))
        .await
        .expect("create indexer")
        .id
}

pub fn dial_of(indexer_id: i64, kind: SearchOutcomeKind, wait: Option<Duration>) -> SearchDial {
    SearchDial {
        outcome: IndexerSearchOutcome {
            indexer_id,
            kind,
            cache: None,
            duration: Duration::from_secs(28),
        },
        reason: format!("indexer said {}", kind.as_str()),
        retry_after: wait,
    }
}

pub async fn throttle(storage: &Storage, id: i64, since: i64, until: i64) {
    let wait = Duration::from_secs(u64::try_from(until - since).expect("a wait"));
    storage
        .sit_outs()
        .note_search(
            since,
            &[dial_of(id, SearchOutcomeKind::RateLimited, Some(wait))],
        )
        .await
        .expect("throttle");
}

pub fn failure(indexer: &str, reason: &str) -> IndexerFailureView {
    IndexerFailureView {
        indexer: indexer.to_owned(),
        reason: reason.to_owned(),
    }
}

pub async fn recorded_outcomes(storage: &Storage) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT i.name, o.outcome, o.cache FROM indexer_search_outcome o
               JOIN indexers i ON i.id = o.indexer_id ORDER BY i.name, o.id",
    )
    .fetch_all(storage.pool().read())
    .await
    .expect("the indexer search outcomes read")
}

pub async fn qbit_add_mock() -> MockServer {
    let server = MockServer::start().await;
    list_under_the_adds_tag(&server).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&server)
        .await;
    server
}

pub async fn list_under_the_adds_tag(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(|request: &Request| {
            let tagged = request.url.query_pairs().any(|(name, _)| name == "tag");
            let listed = if tagged {
                serde_json::json!([{
                    "hash": QBIT_HASH, "name": "New", "category": "cider",
                    "progress": 0.0_f32, "state": "downloading", "size": 1000_u64,
                    "downloaded": 0_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl", "content_path": "/dl/New"
                }])
            } else {
                serde_json::json!([])
            };
            ResponseTemplate::new(200).set_body_json(listed)
        })
        .mount(server)
        .await;
}

pub async fn with_qbit(storage: &Storage, server: &MockServer) {
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            &server.uri(),
        ))
        .await
        .expect("create client");
}

pub fn pack_torrent_bytes(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:infod5:filesl");
    for (path, length) in files {
        out.extend_from_slice(format!("d6:lengthi{length}e4:pathl").as_bytes());
        for component in *path {
            out.extend_from_slice(format!("{}:{component}", component.len()).as_bytes());
        }
        out.extend_from_slice(b"ee");
    }
    out.push(b'e');
    out.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
    out.extend_from_slice(b"ee");
    out
}

pub async fn seed_album_two_tracks(storage: &Storage) -> i64 {
    use cider_storage::{NewAlbum, NewArtist, NewTrack};

    let ts = |secs: i64| Timestamp::from_second(secs).expect("timestamp");
    let placement = Placement::seed(
        storage,
        "/music",
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "Lossless",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )
        },
    )
    .await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            added_at: ts(2),
            ..test_util::new_artist("Pink Floyd", placement, metadata)
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(ts(100)),
            monitored: true,
        })
        .await
        .expect("album");
    for number in 1..=2 {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
    }
    album.id
}

pub async fn mount_torrent_file(
    server: &MockServer,
    at_path: &str,
    bytes: Vec<u8>,
    delay: std::time::Duration,
) {
    Mock::given(method("GET"))
        .and(path(at_path))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(bytes, "application/x-bittorrent")
                .set_delay(delay),
        )
        .mount(server)
        .await;
}

pub fn animals() -> ExpectedAlbum {
    ExpectedAlbum {
        track_titles: vec!["Track 1".to_owned(), "Track 2".to_owned()],
    }
}

pub fn verified_at() -> Timestamp {
    Timestamp::from_second(10_000).expect("a fixed timestamp is representable")
}

pub fn nzb_naming(names: &[&str]) -> Vec<u8> {
    let files = names
        .iter()
        .map(|name| {
            format!(
                "<file poster=\"p@example.invalid\" subject=\"[1/1] - &quot;{name}&quot; yEnc (1/1)\">\
                     <segments><segment bytes=\"1\" number=\"1\">s@news.example.invalid</segment></segments></file>"
            )
        })
        .collect::<Vec<_>>()
        .concat();
    format!("<?xml version=\"1.0\"?><nzb>{files}</nzb>").into_bytes()
}

pub async fn mount_counted_nzb(server: &MockServer, at_path: &str, bytes: Vec<u8>, times: u64) {
    Mock::given(method("GET"))
        .and(path(at_path))
        .respond_with(ResponseTemplate::new(200).set_body_raw(bytes, "application/x-nzb"))
        .expect(times)
        .mount(server)
        .await;
}

pub fn folder_match(audio_files: u32, folder: &str) -> SoulseekMatch {
    SoulseekMatch::of_folders(audio_files, BTreeSet::from([folder.to_owned()]))
        .expect("a named folder makes a match")
}

pub async fn with_soulseek(storage: &Storage, server: &MockServer) {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("k".to_owned()),
            ..test_util::new_download_client("slskd", DownloadClientKind::Soulseek, &server.uri())
        })
        .await
        .expect("create soulseek client");
}

pub async fn client_id_of_kind(storage: &Storage, kind: DownloadClientKind) -> i64 {
    storage
        .download_clients()
        .list()
        .await
        .expect("list clients")
        .into_iter()
        .find(|record| record.kind == kind)
        .expect("a client of the requested kind")
        .id
}

pub async fn qbit_capturing_add_mock(
    server: &MockServer,
    captured: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    list_under_the_adds_tag(server).await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |req: &Request| {
            captured
                .lock()
                .expect("lock add body")
                .extend_from_slice(&req.body);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(server)
        .await;
}

pub async fn create_indexer_of_kind(storage: &Storage, name: &str, kind: TrackerKind, url: String) {
    storage
        .indexers()
        .create(&test_util::new_indexer(name, kind, &url, &[2040]))
        .await
        .expect("create indexer");
}

pub async fn answer_deletes(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains("hashes="))
        .and(body_string_contains("deleteFiles="))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

// `categories` matters: the UI forces empty, but a direct API write can set music categories — the state this exclusion must be safe in.
pub async fn seed_soulseek_indexer_with(
    storage: &Storage,
    server: &MockServer,
    categories: Vec<IndexerCategory>,
) -> i64 {
    storage
        .indexers()
        .create(&NewIndexer {
            categories,
            ..test_util::new_indexer("slskd", TrackerKind::Soulseek, &server.uri(), &[])
        })
        .await
        .expect("create soulseek indexer")
        .id
}

// A mocked slskd whose every search settles at once with no results.
pub async fn settled_slskd_mock() -> MockServer {
    slskd_finding(serde_json::json!([])).await
}

// A mocked slskd whose every search settles at once with these peers' answers.
pub async fn slskd_finding(responses: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "search",
            "isComplete": true,
            "responses": responses
        })))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    server
}

pub async fn initiated_searches(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("wiremock records requests")
        .iter()
        .filter(|request| {
            request.method.as_str() == "POST" && request.url.path() == "/api/v0/searches"
        })
        .count()
}

// A SABnzbd that holds the `cider` category and answers each upload with `nzo_id`; `uploads` uploads are expected.
pub async fn sabnzbd_accepting(nzo_id: &str, uploads: u64) -> MockServer {
    let server = MockServer::start().await;
    // Assembled: SABnzbd's category list and its reply to an upload.
    Mock::given(method("GET"))
        .and(query_param("mode", "get_cats"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(query_param("mode", "addfile"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"status": true, "nzo_ids": [nzo_id]})),
        )
        .expect(uploads)
        .mount(&server)
        .await;
    server
}

pub async fn with_sabnzbd(storage: &Storage, server: &MockServer) -> i64 {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("sab-key".to_owned()),
            ..test_util::new_download_client("sab", DownloadClientKind::Sabnzbd, &server.uri())
        })
        .await
        .expect("create client")
        .id
}

// A `newznab` indexer named `usenet` that serves [`NZB_BYTES`] once.
pub async fn usenet_indexer_serving_the_nzb(storage: &Storage) -> MockServer {
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/getnzb/1.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(NZB_BYTES, "application/x-nzb"))
        .expect(1)
        .mount(&indexer)
        .await;
    create_indexer_of_kind(
        storage,
        "usenet",
        TrackerKind::Newznab,
        format!("{}/api", indexer.uri()),
    )
    .await;
    indexer
}

// Grab the `usenet` indexer's NZB, its link carrying [`INDEXER_KEY`].
pub async fn grab_the_nzb(storage: &Storage, indexer: &MockServer) -> GrabAck {
    SearchService::new(storage, dialling_cache())
        .grab(
            &GrabRelease {
                release_id: "rid".to_owned(),
                title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
                download_url: format!("{}/getnzb/1.nzb?apikey={INDEXER_KEY}", indexer.uri()),
                indexer: Some("usenet".to_owned()),
            },
            None,
            None,
            100,
        )
        .await
        .expect("the NZB is grabbed")
}

pub async fn grabbed_on(storage: &Storage) -> Vec<i64> {
    storage
        .grab_history()
        .list()
        .await
        .expect("list")
        .into_iter()
        .map(|grab| grab.download_client)
        .collect()
}

pub fn grabbed_as(external_id: &str) -> GrabAck {
    GrabAck {
        id: 1,
        release_id: "rid".to_owned(),
        status: "grabbed".to_owned(),
        external_id: Some(external_id.to_owned()),
    }
}
