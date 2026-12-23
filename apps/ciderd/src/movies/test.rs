use std::sync::Arc;

use cider_api::{MovieLibrary, SearchMissingSummary};
use cider_common::base_url::BaseUrl;
use cider_core::{MovieHistoryKind, TmdbId};
use cider_download::{DownloadClientAuthKind, DownloadClientKind};
use cider_events::{BusConfig, EventBus};
use cider_import::{AddMovie, ImportError, SearchResult};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_search::{AdapterCache, ReleaseSearchView};
use cider_storage::test_util::{self, TestStorage, at, seed_title, storage};
use cider_storage::{MovieFilter, NewDownloadClient, Storage};
use cider_test_support::mocks::{QBIT_INFO_HASH, tv_newznab_mock};
use tempfile::TempDir;
use url::Url;
use wiremock::MockServer;

use crate::acquire::shared::test::{
    ALWAYS_BLOCKED_CLIENT_URL, SOULSEEK_URL, qbit_adds, recorded_clients, seed_client,
};
use crate::acquire::test_support::dialling_cache;

use super::MovieCollaborators;
use super::test_support::{
    ROUTED_MAGNET, ROUTED_RELEASE_TITLE, quiet_collaborators, seed_indexer, seed_movie,
    seed_usenet_indexer, unfetched_nzb_host,
};

// Acceptance: the movie auto-grab must fetch a `.torrent`
// URL's bytes and enqueue them inline (the synchronous qBittorrent
// file-part path), not hand qBit the URL to fetch asynchronously.
#[tokio::test]
async fn movie_grab_fetches_torrent_bytes_for_a_torrent_url() {
    use cider_import::{GrabRequest, MovieSearchPort};
    use cider_storage::GrabbedBy;
    use cider_test_support::FakeDownloadClient;

    use crate::acquire::ClientList;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TORRENT_BYTES: &[u8] = b"d8:announce4:test4:infod4:name5:Movieee";
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/movie.torrent"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(TORRENT_BYTES.to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let client = FakeDownloadClient::new();
    let adapter_cache = dialling_cache();
    let router = ClientList::qbittorrent(1, client.clone());
    let adapter = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
    let movie = cider_storage::GrabTarget {
        kind: cider_core::GrabTargetKind::Movie,
        id: 1,
    };
    seed_title(&storage, movie).await;
    let request = GrabRequest {
        movie_id: movie.id,
        release_id: "rid".to_owned(),
        title: "Some.Movie.2024.1080p.WEB-DL".to_owned(),
        download_url: format!("{}/dl/movie.torrent", server.uri()),
        indexer: Some("primary".to_owned()),
        by: GrabbedBy::Cider,
    };

    let handle = adapter.grab(&request, 100).await.expect("grab");

    let grab = storage
        .grab_history()
        .by_external_id("hash-1")
        .await
        .expect("grab history")
        .expect("the grab is recorded");
    assert_eq!(
        (Some("hash-1".to_owned()), 1, Some("primary".to_owned())),
        (handle, grab.download_client, grab.indexer),
        "the grab reports the routed client's handle and records that client",
    );
    assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
    assert_eq!(
        Some(bytes::Bytes::from_static(TORRENT_BYTES)),
        client.last_enqueued_content(),
        "the movie auto-grab must enqueue the fetched torrent bytes, not a bare URL",
    );
    assert_eq!(
        Some(request.title.clone()),
        client.last_enqueued_title(),
        "the movie auto-grab carries the release title to the client",
    );
    storage.close().await;
}

#[tokio::test]
async fn loop_claim_treats_missing_grab_row_as_untargeted() {
    use cider_core::MediaType;

    use crate::acquire::{LoopClaim, loop_claim};

    let TestStorage { storage, dir: _dir } = storage().await;
    // No grab history row for this handle: a genuinely untargeted download is
    // claimed by every loop for its own title match.
    assert!(
        matches!(
            loop_claim(&storage, 1, "unknown-handle", MediaType::Movies).await,
            LoopClaim::Untargeted(None)
        ),
        "a successful read with no row is untargeted, not skipped",
    );
    storage.close().await;
}

#[tokio::test]
async fn loop_claim_skips_on_a_grab_history_read_error() {
    use cider_core::MediaType;

    use crate::acquire::{LoopClaim, loop_claim};

    let TestStorage { storage, dir: _dir } = storage().await;
    // Closing the pool turns every subsequent query into an Err — a transient
    // DB read failure. The loop must skip this download (retry next tick),
    // not fall through to the untargeted title-match path and cross-process it.
    storage.close().await;
    assert!(
        matches!(
            loop_claim(&storage, 1, "any-handle", MediaType::Movies).await,
            LoopClaim::Skip
        ),
        "a grab-history read error must skip, not be treated as untargeted",
    );
}

#[tokio::test]
async fn loop_claim_resolves_the_grab_of_the_completing_client_not_a_shared_handle() {
    use cider_core::{GrabTargetKind, MediaType};
    use cider_storage::{GrabTarget, NewGrab};

    use crate::acquire::{LoopClaim, loop_claim};

    // Two clients hold the same info-hash, each grabbed for a different
    // movie. The import loop that completed a download on client 1 must claim
    // client 1's movie, and client 2's must claim client 2's — resolving by the
    // handle alone would hand both loops whichever grab was recorded most
    // recently.
    let TestStorage { storage, dir: _dir } = storage().await;
    let insert = |client: i64, release: &str, movie_id: i64, at_secs: i64| {
        let storage = &storage;
        let release = release.to_owned();
        async move {
            let movie = GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            };
            seed_title(storage, movie).await;
            storage
                .grab_history()
                .insert(&NewGrab {
                    download_client: client,
                    external_id: Some("hash-shared".to_owned()),
                    media_target: Some(movie),
                    ..test_util::new_grab(&release, "Shared.Hash.1080p", at_secs)
                })
                .await
                .expect("insert grab");
        }
    };
    // Client 2's grab is the newer one — a handle-only lookup would return it
    // for both clients.
    insert(1, "rid-c1", 100, 1_000).await;
    insert(2, "rid-c2", 200, 2_000).await;

    assert!(
        matches!(
            loop_claim(&storage, 1, "hash-shared", MediaType::Movies).await,
            LoopClaim::Claim(claimed) if claimed.target_id == 100,
        ),
        "client 1's completed download claims client 1's movie",
    );
    assert!(
        matches!(
            loop_claim(&storage, 2, "hash-shared", MediaType::Movies).await,
            LoopClaim::Claim(claimed) if claimed.target_id == 200,
        ),
        "client 2's completed download claims client 2's movie",
    );
    storage.close().await;
}

// The metadata provider is never reached by the library read surface, so it needs no live server.
async fn collaborators_with_blocked_client() -> (Arc<MovieCollaborators>, Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "local qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.168.1.10:8080",
        ))
        .await
        .expect("seed a private-url download client");
    let (bus, dispatcher) =
        cider_events::EventBus::start(cider_events::BusConfig::default(), Vec::new())
            .expect("event bus");
    // Keep the dispatcher alive for the bus handle's lifetime — the test
    // process is short-lived and this avoids threading the guard through
    // every caller (the `requests/tests.rs` tempdir precedent).
    std::mem::forget(dispatcher);
    let provider = || {
        TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
            .expect("provider")
    };
    let collaborators = Arc::new(MovieCollaborators::from_parts(
        storage.clone(),
        provider(),
        Arc::new(bus),
        cider_search::AdapterCache::default(),
    ));
    (collaborators, storage, dir)
}

#[tokio::test]
async fn the_library_read_surface_still_serves_with_an_egress_blocked_client() {
    // `get` / `list` / `history` never build a download
    // client, so a blocked stored row must not turn `GET /api/movies` into a
    // 400. A library list must never fail because the download client is
    // unusable.
    let (collaborators, storage, _dir) = collaborators_with_blocked_client().await;

    let listed = MovieLibrary::list(
        collaborators.as_ref(),
        &cider_storage::MovieFilter::default(),
    )
    .await
    .expect("the movie list still serves with an egress-blocked download client");
    assert_eq!(
        Vec::<cider_storage::TrackedMovie>::new(),
        listed,
        "an empty library lists empty, not an error",
    );
    MovieLibrary::get(collaborators.as_ref(), 1)
        .await
        .expect("a movie read still serves with an egress-blocked download client");
    // No movie 1 exists, so history answers MovieNotFound from storage — the
    // answer this regression guards is that it is never an egress error.
    let history = MovieLibrary::history(collaborators.as_ref(), 1).await;
    assert!(
        matches!(
            history,
            Err(cider_import::ImportError::MovieNotFound { id: 1 })
        ),
        "movie history answers from storage with an egress-blocked download client, got {history:?}",
    );
    storage.close().await;
}

// Acceptance (Search missing): the on-demand movie auto-grab returns
// `None` for an absent movie, and for a wanted movie whose indexer offers no
// usable release it reports `considered=1, grabbed=0` — driving the movie
// search-loop machinery, NOT the interactive fan-out that can hang.
#[tokio::test]
async fn search_missing_absent_movie_is_none() {
    use cider_api::MovieLibrary as _;
    let TestStorage { storage, dir: _dir } = storage().await;
    let collaborators = quiet_collaborators(&storage);
    let outcome = collaborators
        .search_missing(9_999, at(10_000))
        .await
        .expect("search-missing");
    assert!(outcome.is_none(), "an absent movie is a clean not-found");
    storage.close().await;
}

#[tokio::test]
async fn search_missing_wanted_movie_with_no_usable_release_grabs_nothing() {
    use cider_api::MovieLibrary as _;
    let TestStorage { storage, dir: _dir } = storage().await;
    let _id = seed_movie(&storage).await;
    // An unparseable release: the movie is wanted (considered) but no release
    // qualifies, so nothing is grabbed and no download client is even reached.
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let summary = collaborators
        .search_missing(1, at(10_000))
        .await
        .expect("search-missing")
        .expect("the movie exists");

    assert_eq!(1, summary.considered, "the wanted movie was considered");
    assert_eq!(0, summary.grabbed, "no usable release, nothing grabbed");
    storage.close().await;
}

fn routed_release(download_url: &str) -> SearchResult {
    SearchResult {
        release_id: "rid-routed".to_owned(),
        title: ROUTED_RELEASE_TITLE.to_owned(),
        download_url: download_url.to_owned(),
        size_bytes: 900_000_000,
        seeders: Some(80),
        score_total: 0,
        quality: "WebDl1080p".to_owned(),
        published_at: 0,
        tracker: Some("primary".to_owned()),
    }
}

async fn manual_grab(
    collaborators: &MovieCollaborators,
    movie_id: i64,
    download_url: &str,
) -> Result<Option<String>, ImportError> {
    cider_api::MovieLibrary::grab(
        collaborators,
        movie_id,
        &routed_release(download_url),
        at(10_000),
    )
    .await
}

#[tokio::test]
async fn a_movie_grab_routes_past_a_lower_id_soulseek_client_to_qbittorrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the magnet routes to the qBittorrent client");

    assert_eq!(
        Some(QBIT_INFO_HASH.to_owned()),
        handle,
        "the grab returns the handle qBittorrent reported",
    );
    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
    assert_eq!(
        vec![qbit_id],
        recorded_clients(&storage).await,
        "the grab row names the client that took the release",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_with_only_a_soulseek_client_is_a_400_and_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let collaborators = quiet_collaborators(&storage);

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("no enabled client accepts a magnet");

    assert!(
        matches!(&err, ImportError::NoCapableClient { detail }
            if detail == "no enabled download client can service this release: a magnet / \
                              .torrent release needs an enabled qBittorrent download client"),
        "the grab names the client it needs, got {err:?}",
    );
    assert_eq!(
        Vec::<i64>::new(),
        recorded_clients(&storage).await,
        "no grab row is recorded",
    );
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(
        history
            .iter()
            .all(|row| row.event != MovieHistoryKind::Grabbed),
        "nothing was recorded as grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_copy_already_downloading_for_its_movie_is_refused_at_a_second_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the first grab goes to qBittorrent");

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("the copy is already downloading for the movie");

    assert!(
        matches!(err, ImportError::AlreadyDownloading),
        "the second grab is refused as already downloading, got {err:?}",
    );
    assert_eq!(
        (1, vec![qbit_id]),
        (qbit_adds(&qbit).await, recorded_clients(&storage).await),
        "qBittorrent got one push and one grab row is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grab_for_a_missing_movie_is_not_found_not_already_downloading() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the copy is open for the seeded movie");
    let missing = movie_id + 999;

    let err = manual_grab(&collaborators, missing, ROUTED_MAGNET)
        .await
        .expect_err("no movie has that id");

    assert!(
        matches!(err, ImportError::MovieNotFound { id } if id == missing),
        "a grab for a missing movie answers not found, got {err:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
        (handle, recorded_clients(&storage).await),
        "the grab passes over the blocked client and lands on the next qBittorrent",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_whose_lowest_capable_client_cannot_be_built_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            // Password mode with no username or password does not build.
            auth_kind: DownloadClientAuthKind::Password,
            ..test_util::new_download_client(
                "qbit with no login",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8090",
            )
        })
        .await
        .expect("store the client that does not build");
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
        (handle, recorded_clients(&storage).await),
        "the grab passes over the client that does not build",
    );
    storage.close().await;
}

const NEEDS_A_USENET_CLIENT: &str = "no enabled download client can service this release: \
                                         an .nzb release needs an enabled SABnzbd or NZBGet \
                                         download client";

#[tokio::test]
async fn a_movie_grab_of_a_newznab_release_needs_a_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let indexer = unfetched_nzb_host().await;
    seed_usenet_indexer(&storage, &indexer).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let err = manual_grab(
        &collaborators,
        movie_id,
        &format!("{}/getnzb/1.nzb?apikey=k", indexer.uri()),
    )
    .await
    .expect_err("no enabled client takes an NZB");

    assert!(
        matches!(&err, cider_import::ImportError::NoCapableClient { detail }
            if detail == NEEDS_A_USENET_CLIENT),
        "the grab names the clients an NZB needs, got {err:?}",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(
        history
            .iter()
            .all(|row| row.event != MovieHistoryKind::Grabbed),
        "nothing was recorded as grabbed",
    );
    storage.close().await;
}

// The REST movie grab names the indexer its release came from, so a Usenet
// release whose `.nzb` link sits on another host than its indexer is told
// from a torrent by that label: by host alone it would be fetched as a
// `.torrent` and pushed to qBittorrent.
#[tokio::test]
async fn a_rest_movie_grab_classifies_a_usenet_release_by_its_indexer_label() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let indexer = unfetched_nzb_host().await;
    seed_usenet_indexer(&storage, &indexer).await;
    let link_host = unfetched_nzb_host().await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    let body = serde_json::json!({
        "release_id": "rid-rest",
        "title": ROUTED_RELEASE_TITLE,
        "download_url": format!(
            "http://localhost:{}/getnzb/1.nzb?apikey=k",
            link_host.address().port()
        ),
        "indexer": "primary",
    });
    let request: cider_api::movie_routes::request::GrabReleaseRequest =
        serde_json::from_value(body).expect("the REST movie grab body carries the indexer");
    let release = SearchResult::from(request);

    let err = cider_api::MovieLibrary::grab(collaborators.as_ref(), movie_id, &release, at(10_000))
        .await
        .expect_err("no enabled client takes an NZB");

    assert!(
        matches!(&err, cider_import::ImportError::NoCapableClient { detail }
            if detail == NEEDS_A_USENET_CLIENT),
        "the grab is the 400 naming the clients an NZB needs, got {err:?}",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    // `link_host`'s `expect(0)` verifies on drop: the link was never fetched.
    storage.close().await;
}

async fn production_shaped_grab<F>(download_url: F) -> Vec<i64>
where
    F: FnOnce(&MockServer) -> String,
{
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    assert_eq!(
        1,
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
        "qBittorrent is client 1",
    );
    assert_eq!(
        2,
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
        "Soulseek is client 2",
    );
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/movie.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"d8:announce4:test4:infod4:name5:Movieee".to_vec()),
        )
        .mount(&tracker)
        .await;
    let collaborators = quiet_collaborators(&storage);

    manual_grab(&collaborators, movie_id, &download_url(&tracker))
        .await
        .expect("the production-shaped grab succeeds");

    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
    let recorded = recorded_clients(&storage).await;
    storage.close().await;
    recorded
}

// A download-client URL the fail-closed default egress policy refuses.
const BLOCKED_CLIENT_URL: &str = "http://192.168.1.10:8080";

fn fail_closed_collaborators(
    storage: &Storage,
    tmdb: Option<&MockServer>,
) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let mut config = TmdbConfig::new("test-key".to_owned()).expect("config");
    if let Some(tmdb) = tmdb {
        config = config.with_base_urls(
            BaseUrl::parse(&format!("{}/3/", tmdb.uri())).expect("tmdb base"),
            Url::parse(&format!("{}/images/", tmdb.uri())).expect("tmdb images"),
        );
    }
    let metadata = TmdbProvider::create(config).expect("provider");
    Arc::new(MovieCollaborators::from_parts(
        storage.clone(),
        metadata,
        Arc::new(bus),
        AdapterCache::default(),
    ))
}

#[tokio::test]
async fn a_movie_refresh_after_a_cached_read_fetches_tmdb_again() {
    use cider_api::MovieLibrary as _;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/533535"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(cider_test_support::mocks::tmdb_movie_body()),
        )
        .expect(2)
        .mount(&tmdb)
        .await;
    let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));

    collaborators
        .refresh_movie(movie_id, at(9_000))
        .await
        .expect("the first refresh");
    collaborators
        .refresh_movie(movie_id, at(9_001))
        .await
        .expect("the second refresh");
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_with_an_egress_blocked_client_is_egress_blocked_and_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("the chosen client is egress-blocked");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the grab rejects with the egress guard's wording, got {err:?}",
    );
    assert_eq!(
        Vec::<i64>::new(),
        recorded_clients(&storage).await,
        "no grab row is recorded",
    );
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(history.is_empty(), "nothing was recorded: {history:?}");
    storage.close().await;
}

// A manual movie search reads indexers only: an egress-blocked download
// client no longer turns it into a 400, nor any other non-grab verb.
#[tokio::test]
async fn manual_movie_search_builds_no_download_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let tmdb = cider_test_support::mocks::tmdb_mock().await;
    let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));
    let movie = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("movie")
        .expect("the seeded movie")
        .movie;

    let searched = cider_api::MovieLibrary::search(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect("the manual search runs with an egress-blocked client");
    assert_eq!(
        ReleaseSearchView::default(),
        searched,
        "the search runs over the (empty) indexer set",
    );
    cider_api::MovieLibrary::list(collaborators.as_ref(), &MovieFilter::default())
        .await
        .expect("the list serves");
    cider_api::MovieLibrary::history(collaborators.as_ref(), movie_id)
        .await
        .expect("the history serves");
    cider_api::MovieLibrary::add(
        collaborators.as_ref(),
        &AddMovie {
            tmdb_id: TmdbId::try_from(cider_test_support::mocks::FIXTURE_TMDB_ID).expect("tmdb id"),
            root_folder_id: movie.root_folder_id,
            quality_profile_id: movie.quality_profile_id,
            monitored: true,
        },
        at(10_000),
    )
    .await
    .expect("the add serves");
    storage.close().await;
}

#[tokio::test]
async fn movie_search_missing_rejects_when_the_only_client_is_egress_blocked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect_err("nothing is left to route to");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the verb rejects with the egress guard's wording, got {err:?}",
    );
    storage.close().await;
}

// A permitted Soulseek client takes no movie release, so a blocked
// qBittorrent beside it leaves the verb nowhere to send one.
#[tokio::test]
async fn movie_search_missing_rejects_when_no_permitted_client_takes_a_movie_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Soulseek,
        "https://slskd.example",
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect_err("no permitted client takes a movie release");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the verb rejects with the blocked qBittorrent's refusal, got {err:?}",
    );
    storage.close().await;
}

// The music leg's shape: a blocked row rejects the verb only when it leaves
// no client to route to.
#[tokio::test]
async fn movie_search_missing_runs_while_another_client_is_permitted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        "https://qbit.example",
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let summary =
        cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
            .await
            .expect("a permitted client is still routable")
            .expect("the movie exists");

    assert_eq!(
        SearchMissingSummary {
            considered: 1,
            rejected: 1,
            ..SearchMissingSummary::default()
        },
        summary,
        "the wanted movie was searched",
    );
    storage.close().await;
}

// Production runs qBittorrent id 1 beside Soulseek id 2, and every movie
// release is a magnet or a `.torrent`: routing must keep each grab on id 1.
#[tokio::test]
async fn a_qbittorrent_only_install_grabs_exactly_as_before() {
    assert_eq!(
        vec![1],
        production_shaped_grab(|_tracker| ROUTED_MAGNET.to_owned()).await,
        "a magnet grab records qBittorrent, client 1",
    );
    assert_eq!(
        vec![1],
        production_shaped_grab(|tracker| format!("{}/dl/movie.torrent", tracker.uri())).await,
        "a .torrent grab records qBittorrent, client 1",
    );
}
