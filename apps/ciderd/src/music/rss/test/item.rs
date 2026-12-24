use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::SignedDuration;
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_core::{GrabStatus, GrabTargetKind, QualityTier, ReleaseType, TrackHistoryKind};
use cider_download::DownloadClientKind;
use cider_search::{Credit, ExpectedAlbum, SearchService, SearchTarget, SoulseekQuery};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    BlocklistKind, CoveredFile, GrabRecord, GrabTarget, MatcherVersion, NewAlbum, NewGrab,
    NewTrack, NewTrackFile, Storage, TrackUpdate,
};
use cider_test_support::{FakeDownloadClient, media_files};

use super::super::{album_is_wanted, music_search_once};
use super::{
    music_profile, one_client, quiet_collaborators, seed_album_under, seed_soulseek_indexer,
};
use crate::acquire::ClientRouter;
use crate::acquire::strategy::TickMetrics;
use crate::acquire::test_support::{dialling_cache, no_throttle};

pub const PEER: &str = "peerB";
pub const COMPILATION: &str = "Music/Drum and Bass Warfare";

struct TwoTierAlbum {
    album_id: i64,
    flac_release_id: String,
    _slskd: MockServer,
}

// An album of `titles` by Pink Floyd whose first `held` tracks hold a file,
// under music root `root`.
pub async fn partly_filled(
    storage: &Storage,
    root: &Path,
    titles: &[&str],
    held: usize,
) -> (i64, Vec<i64>) {
    let titles: Vec<String> = titles.iter().map(|title| (*title).to_owned()).collect();
    let (_artist_id, album_id, tracks) = seed_album_under(
        storage,
        &root.to_string_lossy(),
        "Pink Floyd",
        "Animals",
        &titles,
        Some(at(100)),
    )
    .await;
    for (track_id, title) in tracks.iter().zip(&titles).take(held) {
        let file = root
            .join("Pink Floyd")
            .join("Animals (1977)")
            .join(format!("{title}.flac"));
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: *track_id,
                path: file.to_string_lossy().into_owned(),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(200),
                grab_id: None,
            })
            .await
            .expect("the held track's file");
    }
    (album_id, tracks)
}

pub async fn empty_twice(storage: &Storage, album_id: i64) {
    for _ in 0..2 {
        storage
            .albums()
            .count_empty_search_cycle(album_id)
            .await
            .expect("an empty search is counted");
    }
}

// One Soulseek file row: its path under the peer's share, its slskd length.
pub struct Row {
    pub path: String,
    pub length_secs: Option<u32>,
}

pub fn row(folder: &str, name: &str) -> Row {
    Row {
        path: format!("{folder}/{name}"),
        length_secs: Some(200),
    }
}

fn search_body(rows: &[Row]) -> serde_json::Value {
    let files: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let mut file = serde_json::json!({
                "filename": row.path,
                "size": 30_000_000,
                "bitRate": 1000,
            });
            if let Some(length) = row.length_secs {
                file["length"] = serde_json::json!(length);
            }
            file
        })
        .collect();
    serde_json::json!({
        "id": "search-1",
        "isComplete": true,
        "responses": [{
            "username": PEER,
            "hasFreeUploadSlot": true,
            "uploadSpeed": 500_000,
            "queueLength": 0,
            "files": files,
        }]
    })
}

pub async fn slskd_answering(rows: &[Row]) -> MockServer {
    let server = MockServer::start().await;
    let body = search_body(rows);
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(body.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

// Every query the slskd indexer was asked, in order.
async fn searched(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("the requests are recorded")
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .filter_map(|request| {
            serde_json::from_slice::<serde_json::Value>(&request.body)
                .ok()
                .and_then(|body| body["searchText"].as_str().map(str::to_owned))
        })
        .collect()
}

pub fn soulseek_fake(client: &FakeDownloadClient) -> Arc<dyn ClientRouter> {
    one_client(DownloadClientKind::Soulseek, client)
}

pub struct Library {
    pub storage: Storage,
    _db: TempDir,
    pub root: TempDir,
}

pub async fn library() -> Library {
    let TestStorage { storage, dir } = storage().await;
    Library {
        storage,
        _db: dir,
        root: TempDir::new().expect("library root"),
    }
}

async fn item_grabs(storage: &Storage) -> Vec<(GrabRecord, Vec<Option<i64>>)> {
    let mut grabs = Vec::new();
    for grab in storage.grab_history().list().await.expect("the grabs read") {
        let covered: Vec<Option<i64>> = storage
            .grab_tracks()
            .for_grab(grab.id)
            .await
            .expect("the coverage reads")
            .into_iter()
            .map(|row| row.track_id)
            .collect();
        if !covered.is_empty() {
            grabs.push((grab, covered));
        }
    }
    grabs
}

pub async fn covered_tracks(storage: &Storage) -> Vec<Option<i64>> {
    item_grabs(storage)
        .await
        .into_iter()
        .flat_map(|(_grab, covered)| covered)
        .collect()
}

async fn grabbed_rows(storage: &Storage, track_id: i64) -> usize {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == TrackHistoryKind::Grabbed)
        .count()
}

async fn open_grab_on(storage: &Storage, album_id: Option<i64>, external_id: &str) -> GrabRecord {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(external_id.to_owned()),
            media_target: album_id.map(|id| GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            }),
            ..test_util::new_grab(&format!("rid-{external_id}"), "Drum and Bass Warfare", 1)
        })
        .await
        .expect("the open grab")
}

// The batch handle of a peer folder, as the Soulseek client records it.
fn handle_of(folder: &str) -> String {
    format!(
        "slsk://{PEER}/{}",
        cider_common::path::encode_path_segment(folder)
    )
}

pub async fn folder_release_id(storage: &Storage, titles: &[&str], folder: &str) -> String {
    let pink_floyd = storage
        .artists()
        .list()
        .await
        .expect("the artists read")
        .into_iter()
        .find(|artist| artist.name == "Pink Floyd")
        .expect("the album's artist");
    SearchService::new(storage, dialling_cache())
        .search_soulseek_albums(
            &SoulseekQuery::of("Pink Floyd", folder),
            &ExpectedAlbum {
                track_titles: titles.iter().map(|title| (*title).to_owned()).collect(),
            },
            &Credit::of(&pink_floyd),
            &music_profile(),
            &SearchTarget::free_text(),
            None,
        )
        .await
        .expect("the folder search")
        .kept
        .into_iter()
        .find(|view| view.title == folder)
        .expect("the folder is an album candidate")
        .release_id
}

// A second album of the artist of `album_id`, missing its one track.
pub async fn missing_album(
    storage: &Storage,
    album_id: i64,
    title: &str,
    track: &str,
) -> (i64, i64) {
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("the album reads")
        .expect("the album")
        .artist_id;
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("a second album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: track.to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("its missing track");
    (album.id, track.id)
}

async fn animals_in_flac_and_mp3(lib: &Library) -> TwoTierAlbum {
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 0).await;
    let slskd = slskd_answering(&[
        row("Music/Pink Floyd/Animals [FLAC]", "01 - Dogs.flac"),
        row("Music/Pink Floyd/Animals [FLAC]", "02 - Pigs.flac"),
        row("Music/Pink Floyd/Animals [MP3 320]", "01 - Dogs.mp3"),
        row("Music/Pink Floyd/Animals [MP3 320]", "02 - Pigs.mp3"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let flac_release_id =
        folder_release_id(&lib.storage, &["Dogs", "Pigs"], "Animals [FLAC]").await;
    TwoTierAlbum {
        album_id,
        flac_release_id,
        _slskd: slskd,
    }
}

pub async fn failed_album_grab(storage: &Storage, album_id: i64, release_id: String) -> GrabRecord {
    storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Failed,
            ..test_util::new_grab(&release_id, "Animals [FLAC]", 1)
        })
        .await
        .expect("an earlier grab of the FLAC folder")
}

#[tokio::test]
async fn an_album_empty_twice_searches_its_missing_track_on_its_own() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let first = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;
    let after_one = covered_tracks(&lib.storage).await;
    let second = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_060),
    )
    .await;

    assert_eq!(
        (
            (1, 0),
            Vec::new(),
            (2, 1),
            vec![Some(tracks[1])],
            1,
            Some(2)
        ),
        (
            (first.considered, first.grabbed),
            after_one,
            (second.considered, second.grabbed),
            covered_tracks(&lib.storage).await,
            grabbed_rows(&lib.storage, tracks[1]).await,
            lib.storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads"),
        ),
        "the album's second empty search makes that tick's item pass grab its missing track \
         alone",
    );
    lib.storage.close().await;
}

// The name the item import lands the second track's FLAC copy at, in the
// folder of the album's held file.
pub fn pigs_name(root: &Path) -> PathBuf {
    root.join("Pink Floyd")
        .join("Animals (1977)")
        .join("02 - Pigs.flac")
}

#[tokio::test]
async fn a_copy_whose_name_a_readable_file_holds_is_passed_over_until_the_name_is_free() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let holder = pigs_name(lib.root.path());
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    crate::music::test::write_plain_flac(&holder, 2, "Pigs from another album");
    let held_bytes = std::fs::read(&holder).expect("the holder's bytes");
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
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
    let while_held = (
        searched(&slskd).await,
        covered_tracks(&lib.storage).await,
        std::fs::read(&holder).ok() == Some(held_bytes),
    );
    std::fs::remove_file(&holder).expect("the holder goes");
    music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(20_000),
    )
    .await;

    assert_eq!(
        (
            (
                vec![
                    "Pink Floyd Animals".to_owned(),
                    "Pink Floyd Pigs".to_owned()
                ],
                Vec::new(),
                true
            ),
            vec![Some(tracks[1])],
        ),
        (while_held, covered_tracks(&lib.storage).await),
        "no grab starts of a copy whose name a readable file holds, which stays as it was, \
         and the next pass once the name is free grabs the track",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_readable_file_in_another_format_at_the_track_s_name_keeps_no_copy_out() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let mp3 = pigs_name(lib.root.path()).with_extension("mp3");
    std::fs::create_dir_all(mp3.parent().expect("the album folder")).expect("mkdir");
    std::fs::write(&mp3, media_files::bare_mp3()).expect("write the mp3");
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&FakeDownloadClient::new()),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        vec![Some(tracks[1])],
        covered_tracks(&lib.storage).await,
        "an MP3 at the track's name holds no name a FLAC copy takes",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_copy_whose_name_a_recorded_unreadable_file_holds_is_passed_over() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let holder = pigs_name(lib.root.path());
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    std::fs::write(&holder, b"a FLAC download stopped before its stream").expect("write");
    lib.storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: tracks[0],
            path: holder.to_string_lossy().into_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(200),
            grab_id: None,
        })
        .await
        .expect("a row records the unreadable file");
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&FakeDownloadClient::new()),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (Vec::<Option<i64>>::new(), true),
        (covered_tracks(&lib.storage).await, holder.exists()),
        "a recorded file holds the name whether or not its stream reads, as at the import",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_track_whose_name_an_unreadable_file_holds_is_grabbed() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let holder = pigs_name(lib.root.path());
    std::fs::create_dir_all(holder.parent().expect("the album folder")).expect("mkdir");
    std::fs::write(&holder, b"a FLAC download stopped before its stream").expect("write");
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&FakeDownloadClient::new()),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        vec![Some(tracks[1])],
        covered_tracks(&lib.storage).await,
        "an unreadable file holding the track's name keeps no grab from starting: the \
         download takes its place",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_track_with_no_length_is_searched_once_it_has_one() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let pigs = tracks[1];
    let set_length = |duration_ms| {
        let storage = lib.storage.clone();
        async move {
            storage
                .tracks()
                .update(
                    pigs,
                    &TrackUpdate {
                        title: None,
                        duration_ms: Some(duration_ms),
                    },
                )
                .await
                .expect("the length is written")
                .expect("the track");
        }
    };
    set_length(None).await;
    let slskd = slskd_answering(&[]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);
    let clients = soulseek_fake(&FakeDownloadClient::new());

    music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let without_length = searched(&slskd).await;
    set_length(Some(200_000)).await;
    music_search_once(&collaborators, &clients, no_throttle(), || at(20_000)).await;

    assert_eq!(
        (
            vec!["Pink Floyd Animals".to_owned()],
            vec![
                "Pink Floyd Animals".to_owned(),
                "Pink Floyd Animals".to_owned(),
                "Pink Floyd Pigs".to_owned(),
            ],
        ),
        (without_length, searched(&slskd).await),
        "the album is searched either way; its missing track only once it stores a length",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_album_empty_once_searches_no_item() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    lib.storage
        .albums()
        .count_empty_search_cycle(album_id)
        .await
        .expect("one empty search");
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);
    lib.storage
        .albums()
        .mark_searched(album_id, at(9_999))
        .await
        .expect("the album was just searched");

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        SignedDuration::from_hours(4),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (TickMetrics::default(), Vec::<String>::new(), 0),
        (metrics, searched(&slskd).await, client.enqueued_count()),
        "an album its own searches found empty once searches no track of its own",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn item_searches_run_after_every_album_search_of_the_tick() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    missing_album(&lib.storage, album_id, "Meddle", "Echoes").await;
    let slskd = slskd_answering(&[]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&FakeDownloadClient::new()),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        vec![
            "Pink Floyd Animals".to_owned(),
            "Pink Floyd Meddle".to_owned(),
            "Pink Floyd Pigs".to_owned(),
        ],
        searched(&slskd).await,
        "both albums are searched before the missing track is",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_item_search_sends_soulseek_its_own_spelling() {
    let lib = library().await;
    let (album_id, _tracks) = partly_filled(
        &lib.storage,
        lib.root.path(),
        &["Dogs", "Don't Leave Me Now"],
        1,
    )
    .await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);

    music_search_once(
        &collaborators,
        &soulseek_fake(&FakeDownloadClient::new()),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        vec![
            "Pink Floyd Animals".to_owned(),
            "Pink Floyd Leave Me Now".to_owned(),
        ],
        searched(&slskd).await,
        "the missing track is asked of Soulseek without its word holding an apostrophe",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_tick_takes_at_most_eight_item_searches_and_the_rest_lead_the_next() {
    let lib = library().await;
    let titles: Vec<String> = (0..=10).map(|n| format!("Song {n}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    let (album_id, tracks) = partly_filled(&lib.storage, lib.root.path(), &titles, 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let collaborators = quiet_collaborators(&lib.storage);
    let clients = soulseek_fake(&FakeDownloadClient::new());
    let stamped = |at_secs| {
        let storage = lib.storage.clone();
        let tracks = tracks.clone();
        async move {
            let stamps = storage
                .tracks()
                .last_searched(album_id)
                .await
                .expect("the stamps read");
            tracks
                .iter()
                .skip(1)
                .filter(|track| stamps.get(track) == Some(&at(at_secs)))
                .count()
        }
    };

    let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let first_stamped = stamped(10_000).await;
    let second = music_search_once(&collaborators, &clients, no_throttle(), || at(20_000)).await;
    let leading: Vec<bool> = {
        let stamps = lib
            .storage
            .tracks()
            .last_searched(album_id)
            .await
            .expect("the stamps read");
        tracks
            .iter()
            .skip(9)
            .map(|track| stamps.get(track) == Some(&at(20_000)))
            .collect()
    };

    assert_eq!(
        ((1 + 8, 8), (1 + 8, 8), vec![true, true]),
        (
            (first.considered, first_stamped),
            (second.considered, stamped(20_000).await),
            leading,
        ),
        "each tick searches eight of the ten missing tracks, and the two the first left \
         unsearched lead the second",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_item_search_skips_a_folder_an_open_grab_holds() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    open_grab_on(&lib.storage, None, &handle_of(COMPILATION)).await;
    let slskd = slskd_answering(&[row(
        &format!("{COMPILATION}/CD2"),
        "05 - Pink Floyd - Pigs.flac",
    )])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (2, 0, 0),
        (metrics.considered, metrics.grabbed, client.enqueued_count()),
        "a file of a disc folder whose album folder an open grab holds is passed over",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_album_search_skips_a_folder_an_open_item_grab_holds() {
    let lib = library().await;
    let (album_id, _tracks) = partly_filled(&lib.storage, lib.root.path(), &["Dogs"], 0).await;
    let (other_album, other_track) =
        missing_album(&lib.storage, album_id, "Meddle", "Echoes").await;
    lib.storage
        .grab_tracks()
        .insert_item_grab(
            &NewGrab {
                external_id: Some(handle_of("Music/Pink Floyd - Animals")),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: other_album,
                }),
                ..test_util::new_grab("rid-echoes", "Echoes.flac", 1)
            },
            &[CoveredFile {
                track_id: other_track,
                file: "Echoes.flac".to_owned(),
            }],
        )
        .await
        .expect("the item grab writes")
        .expect("the item grab is recorded");
    let slskd = slskd_answering(&[row("Music/Pink Floyd - Animals", "01 Dogs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (1, 0, 0),
        (metrics.considered, metrics.grabbed, client.enqueued_count()),
        "the album's folder, which another grab's batch holds, is not grabbed",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn an_open_album_grab_holds_the_item_search_and_an_item_grab_holds_the_album_search() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let album_grab = open_grab_on(&lib.storage, Some(album_id), "hash-album").await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let held = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;
    lib.storage
        .grab_history()
        .fail_by_id(album_grab.id, "download stalled", 10_100)
        .await
        .expect("the album grab ends");
    let item = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_200),
    )
    .await;
    let album_wanted = album_is_wanted(&lib.storage, album_id, at(10_300))
        .await
        .expect("the album gate reads");

    assert_eq!(
        (TickMetrics::default(), 1, vec![Some(tracks[1])], false),
        (
            held,
            item.grabbed,
            covered_tracks(&lib.storage).await,
            album_wanted
        ),
        "an open album grab holds the item pass; once it ends the track is grabbed, and that \
         item grab holds the album's search",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_matcher_blocklisted_compilation_folder_is_still_an_item_candidate() {
    let lib = library().await;
    let (album_id, tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let judged = lib
        .storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Failed,
            ..test_util::new_grab(
                &folder_release_id(&lib.storage, &["Pigs"], "Drum and Bass Warfare").await,
                "Drum and Bass Warfare",
                1,
            )
        })
        .await
        .expect("an earlier album grab of the compilation");
    assert!(
        lib.storage
            .blocklist()
            .insert_for_grab(
                &judged,
                "matched no track",
                5_000,
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                },
            )
            .await
            .expect("the matcher entry"),
        "the folder is not this album",
    );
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
        vec![Some(tracks[1])],
        covered_tracks(&lib.storage).await,
        "a folder judged not to be the album still holds the album's missing track",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_file_in_a_temporarily_blocklisted_peer_folder_is_not_an_item_candidate() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(COMPILATION, "05 - Pink Floyd - Pigs.flac")]).await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let refused = lib
        .storage
        .grab_history()
        .insert(&NewGrab {
            status: GrabStatus::Failed,
            ..test_util::new_grab(
                &folder_release_id(&lib.storage, &["Pigs"], "Drum and Bass Warfare").await,
                "Drum and Bass Warfare",
                1,
            )
        })
        .await
        .expect("an earlier grab of the folder");
    assert!(
        lib.storage
            .blocklist()
            .insert_for_grab(
                &refused,
                "no file transferred: 2 rejected by the peer",
                5_000,
                BlocklistKind::Temporary,
            )
            .await
            .expect("the temporary entry"),
        "the peer refused the folder",
    );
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
        (0, Vec::new()),
        (client.enqueued_count(), covered_tracks(&lib.storage).await),
        "a file of a folder its peer just refused is not grabbed",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_barred_flac_copy_leaves_the_track_s_mp3_copy_grabbable() {
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[
        row(COMPILATION, "05 - Pink Floyd - Pigs.flac"),
        row("Music/Classic Rock Anthems", "11 - Pink Floyd - Pigs.mp3"),
    ])
    .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let refused = lib
        .storage
        .grab_history()
        .insert(&NewGrab {
            status: GrabStatus::Failed,
            ..test_util::new_grab(
                &folder_release_id(&lib.storage, &["Pigs"], "Drum and Bass Warfare").await,
                "Drum and Bass Warfare",
                1,
            )
        })
        .await
        .expect("an earlier grab of the FLAC folder");
    assert!(
        lib.storage
            .blocklist()
            .insert_for_grab(
                &refused,
                "no file transferred: 2 rejected by the peer",
                5_000,
                BlocklistKind::Temporary,
            )
            .await
            .expect("the temporary entry"),
        "the peer refused the FLAC folder",
    );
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
        1,
        client.enqueued_count(),
        "with the only FLAC copy barred by its folder's temporary entry, the profile-allowed \
         MP3 320 copy of the track in another folder is grabbed",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_grab_opened_on_the_folder_while_the_item_search_runs_holds_the_file() {
    const ITEM_QUERY: &str = "Pink Floyd Pigs";
    let lib = library().await;
    let (album_id, _tracks) =
        partly_filled(&lib.storage, lib.root.path(), &["Dogs", "Pigs"], 1).await;
    empty_twice(&lib.storage, album_id).await;
    let slskd = slskd_answering(&[row(
        &format!("{COMPILATION}/CD2"),
        "05 - Pink Floyd - Pigs.flac",
    )])
    .await;
    // The track's search waits on slskd, so a grab can open while it runs.
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .and(body_partial_json(
            serde_json::json!({ "searchText": ITEM_QUERY }),
        ))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(search_body(&[row(
                    &format!("{COMPILATION}/CD2"),
                    "05 - Pink Floyd - Pigs.flac",
                )]))
                .set_delay(Duration::from_millis(500)),
        )
        .with_priority(1)
        .mount(&slskd)
        .await;
    seed_soulseek_indexer(&lib.storage, &slskd).await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);
    let ended = AtomicBool::new(false);
    let tick = async {
        let metrics = music_search_once(
            &collaborators,
            &soulseek_fake(&client),
            no_throttle(),
            || at(10_000),
        )
        .await;
        ended.store(true, Ordering::SeqCst);
        metrics
    };
    let another_run = async {
        while !ended.load(Ordering::SeqCst) {
            if searched(&slskd)
                .await
                .iter()
                .any(|query| query == ITEM_QUERY)
            {
                open_grab_on(&lib.storage, None, &handle_of(COMPILATION)).await;
                return true;
            }
            tokio::task::yield_now().await;
        }
        false
    };

    let (metrics, opened) = tokio::join!(tick, another_run);

    assert_eq!(
        (true, 0, 0),
        (opened, metrics.grabbed, client.enqueued_count()),
        "a grab another run opens on the file's album folder while the track's search runs \
         holds the file",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_barred_flac_folder_leaves_the_album_s_mp3_folder_grabbable() {
    let lib = library().await;
    let album = animals_in_flac_and_mp3(&lib).await;
    let refused = failed_album_grab(&lib.storage, album.album_id, album.flac_release_id).await;
    assert!(
        lib.storage
            .blocklist()
            .insert_for_grab(
                &refused,
                "no file transferred: 2 rejected by the peer",
                5_000,
                BlocklistKind::Temporary,
            )
            .await
            .expect("the temporary entry"),
        "the peer refused the FLAC folder",
    );
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (1, Some("Animals [MP3 320]".to_owned()), 0),
        (
            client.enqueued_count(),
            client.last_enqueued_title(),
            metrics.unmatched,
        ),
        "with the album's only FLAC folder barred by a temporary entry, the profile-allowed \
         MP3 320 folder of the same album is grabbed and is no unmatched folder; metrics \
         {metrics:?}",
    );
    lib.storage.close().await;
}

#[tokio::test]
async fn a_judged_flac_folder_leaves_the_album_s_mp3_folder_grabbable() {
    let lib = library().await;
    let album = animals_in_flac_and_mp3(&lib).await;
    let judged = failed_album_grab(&lib.storage, album.album_id, album.flac_release_id).await;
    lib.storage
        .grab_history()
        .stamp_matcher_version_of(
            judged.id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("the running matcher's verdict");
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&lib.storage);

    let metrics = music_search_once(
        &collaborators,
        &soulseek_fake(&client),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        (1, Some("Animals [MP3 320]".to_owned())),
        (client.enqueued_count(), client.last_enqueued_title()),
        "with the album's only FLAC folder judged by the running matcher, the profile-allowed \
         MP3 320 folder of the same album is grabbed; metrics {metrics:?}",
    );
    lib.storage.close().await;
}
