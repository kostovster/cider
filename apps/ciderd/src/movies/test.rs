use cider_storage::Storage;
use cider_storage::test_util::{self, TestStorage, seed_title, storage};
use tempfile::TempDir;

use crate::acquire::test_support::dialling_cache;

use cider_api::MovieLibrary;
use cider_download::DownloadClientKind;
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use std::sync::Arc;

use super::MovieCollaborators;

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
