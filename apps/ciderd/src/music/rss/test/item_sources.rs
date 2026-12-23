use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_core::{GrabTargetKind, TrackHistoryKind, TrackerKind};
use cider_download::DownloadClientKind;
use cider_storage::test_util::{self, at};
use cider_storage::{
    NewDownloadClient, NewIndexer, NewTrackFile, NewTrackHistory, OnDelete, Storage,
};
use cider_test_support::{FakeDownloadClient, media_files};

use super::super::music_search_once;
use super::item::{
    COMPILATION, PEER, Row, covered_tracks, empty_twice, library, partly_filled, row,
    slskd_answering, soulseek_fake,
};
use super::{
    RefusesEveryGrab, build_pack_torrent, mount_torrent, qbit_router, quiet_collaborators,
    seed_download_client, seed_soulseek_indexer, stored_clients,
};
use crate::acquire::import_loop::ImportLeg as _;
use crate::acquire::test_support::{dialling_cache, no_throttle};
use crate::acquire::{ClientList, ClientRouter};
use crate::music::MusicCollaborators;
use crate::music::test::ALBUM_RG;

#[tokio::test]
async fn an_item_grab_s_failure_never_reaches_the_album_s_blocklist_or_backoff() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let refusing = RefusesEveryGrab::new(|| cider_download::DownloadError::CopyRefused {
        reason: "the peer no longer lists the file the grab names".to_owned(),
        fault: cider_download::CopyFault::Peer,
    });
    let clients: Arc<dyn ClientRouter> =
        Arc::new(ClientList::one(1, DownloadClientKind::Soulseek, refusing));
    let collaborators = quiet_collaborators(&lib.storage);

    let ticks = [
        music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await,
        music_search_once(&collaborators, &clients, no_throttle(), || at(20_000)).await,
        music_search_once(&collaborators, &clients, no_throttle(), || at(30_000)).await,
    ];
    let failed_rows = {
        let mut rows = 0;
        for track_id in &tracks {
            rows += lib
                .storage
                .track_history()
                .by_track(*track_id)
                .await
                .expect("history")
                .iter()
                .filter(|row| row.kind == TrackHistoryKind::Failed)
                .count();
        }
        rows
    };

    assert_eq!(
        (
            [1, 1, 0],
            0,
            0,
            cider_storage::ConsecutiveFailures::none(),
            1,
        ),
        (
            ticks.map(|tick| tick.errored),
            lib.storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .len(),
            failed_rows,
            lib.storage
                .track_history()
                .album_failures(album_id)
                .await
                .expect("the album failures read"),
            lib.storage
                .grab_refusals()
                .barred_for_track(tracks[1], 30_000)
                .await
                .expect("the track's refusals read")
                .len(),
        ),
        "a copy refused twice for the track is judged for it alone: no blocklist entry, no \
         failed row and no backoff for the album, and the third search passes it over",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_soulseek_file_of_another_length_is_not_grabbed() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[Row {
        path: format!("{COMPILATION}/05 - Pink Floyd - Pigs.flac"),
        length_secs: Some(204),
    }])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        0,
        client.enqueued_count(),
        "a file slskd reports 4 s longer than the track is not grabbed",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_album_grab_claim_holds_an_item_grab_of_its_track() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);
    let claim = lib
        .storage
        .claim_grab("music", &tracks)
        .expect("an album search holds its tracks' claim");

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;
    drop(claim);

    assert_eq!(
        (0, 0),
        (metrics.grabbed, client.enqueued_count()),
        "while another run grabs the album, the item pass leaves its track",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn two_missing_tracks_of_one_album_are_grabbed_by_two_item_grabs() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs", "Sheep"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[
        row(COMPILATION, "05 - Pink Floyd - Pigs.flac"),
        row("Music/Classic Rock Anthems", "11 - Pink Floyd - Sheep.flac"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let mut covered = covered_tracks(&lib.storage).await;
    covered.sort_unstable();
    assert_eq!(
        (vec![Some(tracks[1]), Some(tracks[2])], 2),
        (covered, client.enqueued_count()),
        "an open item grab of one track leaves the album's other missing track searchable",
    );
    lib.storage.close().await;
}

// The copy landed and was deleted for another one a month ago. No matcher's
// verdict bars it, as after an update that moves the matching rules.
async fn grabs_after_a_delete(rejected: bool) -> usize {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let clients = soulseek_fake(&client);
    let collaborators = quiet_collaborators(&lib.storage);
    music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let grab = lib
        .storage
        .grab_history()
        .list()
        .await
        .expect("the grabs read")
        .remove(0);
    lib.storage
        .grab_history()
        .mark_imported_by_hand(grab.id, 10_100)
        .await
        .expect("the grab ends");
    let files = lib.storage.track_files();
    let file = files
        .insert(&NewTrackFile {
            track_id: tracks[1],
            path: "/music/Pink Floyd/Animals (1977)/02 - Pigs.flac".to_owned(),
            size_bytes: 5,
            quality: None,
            parsed: None,
            imported_at: at(10_100),
            grab_id: Some(grab.id),
        })
        .await
        .expect("the landed file");
    let rejection = lib
        .storage
        .blocklist()
        .rejection_of(&grab, Some(tracks[1]), at(10_200))
        .await
        .expect("what the rejection bars");
    files
        .delete_recorded(
            file.id,
            &file.path,
            file.grab_id,
            &NewTrackHistory {
                track_id: tracks[1],
                kind: TrackHistoryKind::Deleted,
                release_title: None,
                created_at: at(10_200),
            },
            Some(OnDelete::GetAnother(rejected.then_some(&rejection))),
        )
        .await
        .expect("the delete");

    for tick in 0..3 {
        music_search_once(&collaborators, &clients, no_throttle(), || {
            at(2_600_000 + tick * 60)
        })
        .await;
    }
    let grabs = client.enqueued_count();
    lib.storage.close().await;
    grabs
}

#[tokio::test]
async fn a_copy_rejected_for_a_track_is_passed_over_by_its_later_searches() {
    assert_eq!(
        (2, 1),
        (
            grabs_after_a_delete(false).await,
            grabs_after_a_delete(true).await,
        ),
        "the one copy of the song is grabbed again unless the operator rejected it",
    );
}

#[tokio::test]
async fn a_live_torrent_is_not_an_item_candidate() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let tracker = MockServer::start().await;
    let live = format!("{}/t/live.torrent", tracker.uri());
    let studio = format!("{}/t/studio.torrent", tracker.uri());
    mount_torznab(
        &tracker,
        &[
            ("Pink Floyd - Live at Pompeii [FLAC]", &live, 900),
            ("Pink Floyd - Echoes The Best Of [FLAC]", &studio, 10),
        ],
    )
    .await;
    for (at_path, name) in [
        ("/t/live.torrent", "Pompeii"),
        ("/t/studio.torrent", "Echoes"),
    ] {
        mount_torrent(
            &tracker,
            at_path,
            build_pack_torrent(
                name,
                &[
                    (&["05 Pigs.flac"], 30_000_000),
                    (&["06 Echoes.flac"], 30_000_000),
                ],
            ),
        )
        .await;
    }
    seed_torznab(&lib.storage, &tracker).await;
    seed_download_client(&lib.storage).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);
    let qbit = qbit_router(&client);

    music_search_once(&collaborators, &qbit, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (Some(studio), vec![Some(tracks[1])]),
        (
            client.last_enqueued_url(),
            covered_tracks(&lib.storage).await
        ),
        "the live torrent is passed over for the one whose name names no other version",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn the_item_search_does_not_query_a_magnet_only_indexer() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let apibay = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/q.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&apibay)
        .await;
    lib.storage
        .indexers()
        .create(&NewIndexer {
            auth: cider_core::IndexerAuth::None,
            ..test_util::new_indexer("tpb", TrackerKind::ThePirateBay, &apibay.uri(), &[3040])
        })
        .await
        .expect("the magnet-only indexer");
    seed_download_client(&lib.storage).await;
    let collaborators = quiet_collaborators(&lib.storage);
    let qbit = qbit_router(&FakeDownloadClient::new());

    music_search_once(&collaborators, &qbit, no_throttle(), || at(10_000)).await;
    let queries: Vec<String> = apibay
        .received_requests()
        .await
        .expect("the requests are recorded")
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _value)| key == "q")
                .map(|(_key, query)| query.into_owned())
        })
        .collect();

    assert_eq!(
        (true, false),
        (
            queries.iter().any(|query| query == "Pink Floyd Animals"),
            queries.iter().any(|query| query == "Pink Floyd Pigs"),
        ),
        "The Pirate Bay answers the album search, never the track's: {queries:?}",
    );
    lib.storage.close().await;
}

async fn mount_torznab(server: &MockServer, items: &[(&str, &str, u32)]) {
    let items: Vec<String> = items
        .iter()
        .map(|(title, link, seeders)| {
            format!(
                r#"<item><title>{title}</title>
                   <enclosure url="{link}" length="900000000" type="application/x-bittorrent"/>
                   <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
                   <torznab:attr name="seeders" value="{seeders}"/>
                   <torznab:attr name="category" value="3040"/></item>"#
            )
        })
        .collect();
    let items = items.concat();
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"<?xml version="1.0"?><rss><channel>{items}</channel></rss>"#
        )))
        .mount(server)
        .await;
}

async fn seed_torznab(storage: &Storage, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "tracker",
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[3040],
        ))
        .await
        .expect("the torrent indexer");
}

// A Soulseek file whose tags name another release: its compilation's album
// and artist, its own title and a 200 s stream.
fn write_compilation_flac(path: &Path, title: &str) {
    use lofty::config::WriteOptions;
    use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
    use lofty::tag::{Tag, TagType};
    let stream = media_files::flac(Duration::from_secs(200), 16, 44_100).expect("a FLAC stream");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the download folder");
    }
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(5);
    tag.set_title(title.to_owned());
    tag.set_album("Drum and Bass Warfare".to_owned());
    tag.insert_text(ItemKey::AlbumArtist, "Various Artists".to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

#[tokio::test]
async fn a_partly_filled_album_gets_its_missing_track_from_a_compilation_folder_end_to_end() {
    const FILE: &str = "05 - Pink Floyd - Pigs.flac";
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    let album_folder = lib.root.path().join("Pink Floyd").join("Animals (1977)");
    crate::music::test::write_flac(&album_folder.join("Dogs.flac"), 1, "Dogs", ALBUM_RG);
    let slskd = slskd_answering(&[row(COMPILATION, FILE)]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let downloads = TempDir::new().expect("slskd downloads");
    let transfers = slskd_transfers(FILE).await;
    seed_slskd_client(&lib.storage, &transfers, downloads.path()).await;
    write_compilation_flac(
        &downloads.path().join("Drum and Bass Warfare").join(FILE),
        "Pigs",
    );
    let collaborators = quiet_collaborators(&lib.storage);
    let clients = stored_clients(&lib.storage);

    let ticks = [
        music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await,
        music_search_once(&collaborators, &clients, no_throttle(), || at(10_060)).await,
    ];
    let empty_cycles = lib
        .storage
        .albums()
        .empty_search_cycles(album_id)
        .await
        .expect("the count reads");
    import_soulseek(&collaborators, &lib.storage).await;
    let landed = lib
        .storage
        .track_files()
        .by_track(tracks[1])
        .await
        .expect("the track's files");
    let tags = landed
        .first()
        .map(|file| album_and_title(&file.path))
        .expect("a landed file");

    assert_eq!(
        (
            [0, 1],
            Some(2),
            album_folder.join("02 - Pigs.flac"),
            (Some("Animals".to_owned()), Some("Pigs".to_owned())),
            true,
        ),
        (
            ticks.map(|tick| tick.grabbed),
            empty_cycles,
            PathBuf::from(&landed[0].path),
            tags,
            lib.storage
                .tracks()
                .wanted_without_file(album_id)
                .await
                .expect("the missing tracks read")
                .is_empty(),
        ),
        "two empty album searches, then the track alone from a compilation folder, landed \
         renamed and retagged in the album's folder, and the album holds every track",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_one_song_album_gets_its_song_out_of_a_bigger_folder_end_to_end() {
    const FILE: &str = "05 - Pink Floyd - Pigs.flac";
    let lib = library().await;
    let (album_id, tracks) = partly_filled(&lib.storage, lib.root.path(), &["Pigs"], 0).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, FILE)]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let downloads = TempDir::new().expect("slskd downloads");
    let transfers = slskd_transfers(FILE).await;
    seed_slskd_client(&lib.storage, &transfers, downloads.path()).await;
    write_compilation_flac(
        &downloads.path().join("Drum and Bass Warfare").join(FILE),
        "Pigs",
    );
    let collaborators = quiet_collaborators(&lib.storage);
    let clients = stored_clients(&lib.storage);

    let tick = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let refused_for: Vec<i64> = lib
        .storage
        .grab_refusals()
        .newest_by_target(GrabTargetKind::Album)
        .await
        .expect("the album refusals read")
        .into_iter()
        .map(|refusal| refusal.target.id)
        .collect();
    import_soulseek(&collaborators, &lib.storage).await;
    let landed: Vec<String> = lib
        .storage
        .track_files()
        .by_track(tracks[0])
        .await
        .expect("the track's files")
        .into_iter()
        .map(|file| file.path)
        .collect();

    assert_eq!(
        (
            1,
            vec![album_id],
            vec![
                lib.root
                    .path()
                    .join("Pink Floyd")
                    .join("Animals (1970)")
                    .join("01 - Pigs.flac")
            ],
            vec![(Some("Animals".to_owned()), Some("Pigs".to_owned()))],
            true,
        ),
        (
            tick.grabbed,
            refused_for,
            landed.iter().map(PathBuf::from).collect::<Vec<_>>(),
            landed
                .iter()
                .map(|path| album_and_title(path))
                .collect::<Vec<_>>(),
            lib.storage
                .tracks()
                .wanted_without_file(album_id)
                .await
                .expect("the missing tracks read")
                .is_empty(),
        ),
        "the folder search still starts the bigger folder, which is refused as changed, and \
         the song alone comes out of it, landed renamed and retagged in the album's folder",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_one_song_album_s_item_search_passes_over_another_artist_s_copy_of_its_song() {
    const FILE: &str = "05 - Pink Floyd - Pigs.flac";
    let lib = library().await;
    let (album_id, tracks) = partly_filled(&lib.storage, lib.root.path(), &["Pigs"], 0).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[
        row("Music/A Singles Box", "01 - Pigs.flac"),
        row(COMPILATION, FILE),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let downloads = TempDir::new().expect("slskd downloads");
    let transfers = slskd_transfers(FILE).await;
    seed_slskd_client(&lib.storage, &transfers, downloads.path()).await;
    let collaborators = quiet_collaborators(&lib.storage);
    let clients = stored_clients(&lib.storage);

    music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let mut covered = Vec::new();
    for grab in lib.storage.grab_history().list().await.expect("the grabs") {
        for row in lib
            .storage
            .grab_tracks()
            .for_grab(grab.id)
            .await
            .expect("the coverage reads")
        {
            covered.push((row.track_id, row.file));
        }
    }

    assert_eq!(
        vec![(Some(tracks[0]), FILE.to_owned())],
        covered,
        "the one item grab takes the file whose folder or name names the album artist",
    );
    lib.storage.close().await;
}

async fn import_soulseek(collaborators: &Arc<MusicCollaborators>, storage: &Storage) {
    let built = crate::acquire::enabled_download_clients(storage, &dialling_cache())
        .await
        .expect("the clients build");
    let slsk = built
        .iter()
        .find(|client| client.kind == DownloadClientKind::Soulseek)
        .expect("the slskd client");
    collaborators
        .import_client(
            1,
            slsk.client.as_ref(),
            &mut crate::music::import::progress::ZeroProgressTracker::default(),
        )
        .await
        .expect("the import tick");
}

fn album_and_title(path: &str) -> (Option<String>, Option<String>) {
    use lofty::prelude::{Accessor as _, TaggedFileExt as _};
    let tagged = lofty::read_from_path(path).expect("the landed file reads");
    let tag = tagged.primary_tag().expect("the landed file's tag");
    (
        tag.album().map(Cow::into_owned),
        tag.title().map(Cow::into_owned),
    )
}

// slskd's transfer side for the e2e: the compilation folder's listing, a batch
// that takes the file, and the file transferred.
async fn slskd_transfers(file: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v0/users/{PEER}/directory")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": COMPILATION,
                "fileCount": 2,
                "files": [
                    {"filename": "04 - Other Artist - Other Song.flac", "size": 30_000_000},
                    {"filename": file, "size": 30_000_000}
                ]
            }])),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v0/transfers/downloads/batches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e12", "username": PEER, "transfers": []},
            "failures": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "username": PEER,
                "directories": [{
                    "directory": COMPILATION,
                    "files": [{
                        "id": "f5",
                        "filename": file,
                        "state": "Completed, Succeeded",
                        "size": 30_000_000,
                        "bytesTransferred": 30_000_000
                    }]
                }]
            }])),
        )
        .mount(&server)
        .await;
    server
}

async fn seed_slskd_client(storage: &Storage, server: &MockServer, downloads: &Path) {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            password: Some("k".to_owned()),
            downloads_dir: Some(downloads.to_string_lossy().into_owned()),
            ..test_util::new_download_client("slskd", DownloadClientKind::Soulseek, &server.uri())
        })
        .await
        .expect("the slskd client");
}
