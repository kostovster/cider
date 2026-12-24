use cider_core::{GrabStatus, GrabTargetKind};
use cider_download::{DownloadClientKind, FileSelection, WantedFiles};
use cider_events::{BusConfig, EventBus};
use cider_search::GrabFiles;
use cider_storage::MatcherVersion;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_test_support::FakeDownloadClient;
use wiremock::MockServer;

use crate::acquire::shared::test::seed_client;
use crate::acquire::test_support::no_throttle;

use super::super::music_search_once;
use super::{
    ANIMALS_QUERY, MusicTorrent, PINK_FLOYD_QUERY, RELEASE_MAGNET, blocklisted_titles,
    build_pack_torrent, enqueued_slugs, grabbed_once, mount_torrent, numbered_flacs, pack_release,
    pink_floyd_discography, qbit_router, quiet_collaborators, seed_artist_album_tracks,
    seed_download_client, seed_indexer, serve_music_answers, stored_clients,
};

// The runtime dial guard refuses `127.0.0.1` under the fail-closed default.
fn permissive_egress() -> cider_common::settings_validation::EgressPolicy {
    cider_common::settings_validation::EgressPolicy::new(true)
}

#[tokio::test]
async fn a_pack_grab_enqueues_only_the_wanted_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let album = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("by_id")
        .expect("album");
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let mut release = pack_release("packid", RELEASE_MAGNET);
    let wanted = WantedFiles::new(vec![
        "Animals/01 - Track 1.flac".to_owned(),
        "Animals/02 - Track 2.flac".to_owned(),
    ])
    .expect("the pack has files");
    release.files = GrabFiles::Pack(FileSelection::Only(wanted.clone()));

    super::super::grab_for_album(
        &cider_search::SearchService::new(
            &storage,
            cider_search::AdapterCache::with_policy(permissive_egress()),
        ),
        &storage,
        &EventBus::start(BusConfig::default(), Vec::new())
            .expect("event bus")
            .0,
        routed.as_ref(),
        &album,
        &release,
        at(10_000),
    )
    .await
    .expect("pack grab ok");

    assert_eq!(
        Some(FileSelection::Only(wanted)),
        client.last_enqueued_files(),
        "the client is handed only the wanted album's file paths",
    );
    assert!(
        storage
            .grab_history()
            .has_open_grab(GrabTargetKind::Album, album_id)
            .await
            .expect("open grab"),
        "the pack grab is recorded so the import loop can claim it",
    );
    storage.close().await;
}

// The MANUAL album picker (`search_album`) surfaces an artist-fallback
// pack when the album-scoped search finds nothing — the same trigger the auto
// loop uses — and flags it `pack` for the badge. The empty album query drops
// to the artist query, whose pack is verified to contain this album.
#[tokio::test]
async fn search_album_surfaces_a_verified_pack_when_the_album_search_is_empty() {
    use cider_api::music_routes::port::ArtistLibrary;
    use cider_test_support::mocks::artist_fallback_newznab_mock;

    let TestStorage { storage, dir: _dir } = storage().await;
    // Seeds artist "Pink Floyd", album "Animals", tracks "Track 1"/"Track 2".
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

    // A tracker serving a discography pack whose "Animals" folder holds the two
    // wanted tracks alongside a sibling album (so it is a strict subset).
    let tracker = MockServer::start().await;
    mount_torrent(
        &tracker,
        "/pack.torrent",
        build_pack_torrent(
            "Pink Floyd Discography",
            &[
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
                (&["Meddle", "01 - Echoes.flac"], 10),
            ],
        ),
    )
    .await;
    let pack_url = format!("{}/pack.torrent", tracker.uri());

    // The album query "Pink Floyd Animals" returns nothing; the artist-level
    // fallback query "Pink Floyd" returns the FLAC pack.
    let newznab = artist_fallback_newznab_mock(
        "Pink Floyd Animals",
        "Pink Floyd",
        "Pink Floyd Discography FLAC",
        &pack_url,
    )
    .await;
    seed_indexer(&storage, "primary", &newznab).await;

    let collaborators = quiet_collaborators(&storage);
    let releases = ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
        .await
        .expect("search_album")
        .releases;

    assert_eq!(
        1,
        releases.len(),
        "the verified pack is surfaced: {releases:?}"
    );
    assert!(
        matches!(releases[0].files, GrabFiles::Pack(_)),
        "the surfaced pack is flagged for the badge"
    );
    assert!(
        releases[0].title.contains("Discography"),
        "the surfaced release is the discography pack: {}",
        releases[0].title,
    );
    storage.close().await;
}

fn other_pink_floyd_releases() -> [MusicTorrent<'static>; 2] {
    [
        MusicTorrent {
            slug: "meddle",
            title: "Pink Floyd - Meddle (1971) [FLAC]",
            seeders: 150,
            files: numbered_flacs(&["Echoes"]),
        },
        MusicTorrent {
            slug: "animals-live",
            title: "Pink Floyd - Animals (Live In Oakland 1977) [FLAC]",
            seeders: 90,
            files: numbered_flacs(&["Track 1", "Track 2"]),
        },
    ]
}

// The album check runs before the empty test, so a search whose every
// release is another album still reaches the artist-pack fallback: the pack
// holding the album is grabbed, only its files downloading.
#[tokio::test]
async fn the_loop_falls_back_to_the_artist_pack_when_every_album_release_is_another_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let fixture = serve_music_answers(&[
        (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
        (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let routed = qbit_router(&client);
    let _metrics = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

    assert_eq!(
        grabbed_once("discography"),
        enqueued_slugs(&client, &fixture.tracker),
        "the artist pack holding the album is grabbed once every album release is refused",
    );
    assert_eq!(
        Some(FileSelection::Only(
            WantedFiles::new(vec![
                "Animals/01 - Track 1.flac".to_owned(),
                "Animals/02 - Track 2.flac".to_owned(),
            ])
            .expect("the album has files"),
        )),
        client.last_enqueued_files(),
        "the pack is enqueued with only the album's files",
    );
    storage.close().await;
}

const LISTED_HASH: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

// One link: the search's file-list check gets a `.torrent`, the grab's fetch
// a redirect to a magnet.
async fn serve_a_torrent_then_a_magnet(tracker: &MockServer, at_path: &str, bytes: Vec<u8>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, Request, ResponseTemplate};

    let fetches = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path(at_path))
        .respond_with(move |_request: &Request| {
            if fetches.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/x-bittorrent")
                    .set_body_bytes(bytes.clone())
            } else {
                ResponseTemplate::new(301).insert_header(
                    "location",
                    format!("magnet:?xt=urn:btih:{LISTED_HASH}").as_str(),
                )
            }
        })
        .with_priority(1)
        .mount(tracker)
        .await;
}

// A qBittorrent holding the magnet's torrent for another grab, which no
// request may change.
async fn qbit_listing_the_magnet() -> MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let qbit = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "hash": LISTED_HASH, "name": "Pink Floyd Discography", "category": "cider",
                "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                "downloaded": 500_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl",
                "content_path": "/dl/Pink Floyd Discography"
            }])),
        )
        .mount(&qbit)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "name": "Discography/Animals/01 - Track 1.flac" },
            { "name": "Discography/Animals/02 - Track 2.flac" },
            { "name": "Discography/Meddle/01 - Echoes.flac" },
        ])))
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(0)
        .mount(&qbit)
        .await;
    qbit
}

#[tokio::test]
async fn a_pack_whose_link_turns_into_a_listed_magnet_is_refused_and_blocklisted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let _seeded = seed_artist_album_tracks(&storage, 2).await;
    let pack = pink_floyd_discography();
    let fixture = serve_music_answers(&[
        (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
        (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
    ])
    .await;
    serve_a_torrent_then_a_magnet(
        &fixture.tracker,
        "/discography.torrent",
        build_pack_torrent(
            pack.title,
            &[
                (&["Animals", "01 - Track 1.flac"], 10),
                (&["Animals", "02 - Track 2.flac"], 10),
                (&["Meddle", "01 - Echoes.flac"], 10),
            ],
        ),
    )
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let qbit = qbit_listing_the_magnet().await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let first = music_search_once(
        &collaborators,
        &stored_clients(&storage),
        no_throttle(),
        || at(10_000),
    )
    .await;
    let after_first = blocklisted_titles(&storage).await;
    // Five hours on, past the 4 h backoff the first refusal started.
    let second = music_search_once(
        &collaborators,
        &stored_clients(&storage),
        no_throttle(),
        || at(28_000),
    )
    .await;
    let changes: Vec<String> = qbit
        .received_requests()
        .await
        .expect("the mock server records requests")
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|request| request.url.path().to_owned())
        .collect();

    assert_eq!(
        (
            (0, 1),
            Vec::new(),
            (0, 1),
            vec![Some(pack.title.to_owned())],
            Vec::<String>::new(),
        ),
        (
            (first.grabbed, first.errored),
            after_first,
            (second.grabbed, second.errored),
            blocklisted_titles(&storage).await,
            changes,
        ),
        "each grab is refused, the second refusal blocklists the copy, and the listed \
             torrent is never restricted, started or removed",
    );
    storage.close().await;
}

// A pack the running matcher already judged for the album is passed over
// before the pack check too, so the next pack holding the album is checked
// and grabbed rather than the fallback ending on the judged one.
#[tokio::test]
async fn a_judged_top_pack_does_not_hide_the_next_pack() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let boxset = MusicTorrent {
        slug: "boxset",
        title: "Pink Floyd - The Studio Albums Box Set [FLAC]",
        seeders: 60,
        ..pink_floyd_discography()
    };
    let fixture = serve_music_answers(&[
        (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
        (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography(), boxset]),
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();
    let routed = qbit_router(&client);
    let repo = storage.grab_history();

    let _first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
    let first = enqueued_slugs(&client, &fixture.tracker);
    let grab = repo
        .list()
        .await
        .expect("grabs")
        .pop()
        .expect("the first tick's grab");
    repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
        .await
        .expect("imported");
    repo.stamp_matcher_version(
        grab.download_client,
        &grab.external_id.clone().expect("handle"),
        album_id,
        MatcherVersion::new(cider_import::MATCHER_VERSION),
    )
    .await
    .expect("stamp");
    let _second = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
    let second = enqueued_slugs(&client, &fixture.tracker);

    assert_eq!(
        (grabbed_once("discography"), 2, Some("boxset".to_owned())),
        (first, second.count, second.last),
        "the second tick grabs the pack the judged one ranked above",
    );
    storage.close().await;
}

// The picker's fallback likewise still runs when the album query
// answered with nothing but other releases, and offers the pack flagged.
#[tokio::test]
async fn the_picker_falls_back_to_the_artist_pack_when_every_album_release_is_another_album() {
    use cider_api::music_routes::port::ArtistLibrary;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let fixture = serve_music_answers(&[
        (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
        (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
    ])
    .await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let offered: Vec<(String, bool)> =
        ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| {
                let pack = matches!(release.files, GrabFiles::Pack(_));
                (release.title, pack)
            })
            .collect();

    assert_eq!(
        vec![(pink_floyd_discography().title.to_owned(), true)],
        offered,
        "only the verified pack is offered, flagged as one",
    );
    storage.close().await;
}
