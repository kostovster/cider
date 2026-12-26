// Titles deleted while their downloads run, through the real binary and each delete route: the
// client is asked to remove every download only they were waiting for, with its files.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use url::form_urlencoded;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use cider_core::{DownloadClientKind, GrabTargetKind, MediaType, ReleaseType};
use cider_storage::test_util::{self, Placement};
use cider_storage::{GrabTarget, NewAlbum, NewGrab, Storage};
use cider_test_support::Harness;

const HMAC_KEY: &str = "e2e-delete-takes-downloads-hmac-key";
const SEED_UNIX: i64 = 978_307_200;
const REMOVE_PATH: &str = "/api/v2/torrents/delete";

const SHARED_WITH_ANOTHER_FILM: u8 = 1;
const FILM: u8 = 2;
const SERIES: u8 = 3;
const ALBUM: u8 = 4;
const ARTISTS_FIRST_ALBUM: u8 = 5;
const ARTISTS_SECOND_ALBUM: u8 = 6;
const TORRENTS: [u8; 6] = [
    SHARED_WITH_ANOTHER_FILM,
    FILM,
    SERIES,
    ALBUM,
    ARTISTS_FIRST_ALBUM,
    ARTISTS_SECOND_ALBUM,
];

fn info_hash(torrent: u8) -> String {
    format!("{torrent:040x}")
}

#[tokio::test]
async fn a_deleted_title_takes_its_running_downloads_and_their_files_from_the_client() {
    // Answers nothing: no delete asks a provider.
    let provider = MockServer::start().await;
    let qbit = downloading_qbit().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let library = builder.dir().join("library");
    let Seeded { api_key, titles } = seed(builder.db_path(), &library, &qbit.uri()).await;
    let harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n\n\
             [metadata.music]\nbase_url = \"{uri}/ws/2/\"\n",
            uri = provider.uri()
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");

    let mut answers = Vec::new();
    for title in &titles {
        let answer = reqwest::Client::new()
            .delete(harness.url(title))
            .bearer_auth(&api_key)
            .send()
            .await
            .expect("the delete is answered");
        answers.push(answer.status());
    }
    assert_eq!(
        vec![StatusCode::NO_CONTENT; titles.len()],
        answers,
        "each title is deleted",
    );

    let expected: BTreeSet<Removal> = [
        FILM,
        SERIES,
        ALBUM,
        ARTISTS_FIRST_ALBUM,
        ARTISTS_SECOND_ALBUM,
    ]
    .map(|torrent| Removal {
        hash: info_hash(torrent),
        with_files: true,
    })
    .into();
    let removed = daemon::eventually(
        Duration::from_secs(20),
        Duration::from_millis(100),
        async || {
            let removed = removals(&qbit).await;
            if expected.is_subset(&removed) {
                Ok(removed)
            } else {
                Err(format!(
                    "the client was asked to remove {removed:?}, not {expected:?}"
                ))
            }
        },
    )
    .await;
    assert_eq!(
        expected, removed,
        "the torrent another film's grab waits on stays",
    );
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Removal {
    hash: String,
    with_files: bool,
}

async fn removals(qbit: &MockServer) -> BTreeSet<Removal> {
    qbit.received_requests()
        .await
        .expect("the requests are recorded")
        .iter()
        .filter(|request| request.url.path() == REMOVE_PATH)
        .map(|request| {
            let form: BTreeMap<String, String> =
                form_urlencoded::parse(&request.body).into_owned().collect();
            Removal {
                hash: form["hashes"].clone(),
                with_files: form["deleteFiles"] == "true",
            }
        })
        .collect()
}

async fn downloading_qbit() -> MockServer {
    let server = MockServer::builder().start().await;
    let torrents: Vec<Value> = TORRENTS
        .iter()
        .map(|&torrent| {
            json!({
                "hash": info_hash(torrent),
                "name": format!("Release {torrent}"),
                "category": "cider",
                "progress": 0.4_f32,
                "state": "downloading",
                "size": 11_800_000_000_u64,
                "downloaded": 4_700_000_000_u64,
                "dlspeed": 1_000_000_u64,
                "eta": 7_100_i64,
                "save_path": "/downloads",
                "content_path": format!("/downloads/Release {torrent}"),
            })
        })
        .collect();
    for (verb, route, answer) in [
        (
            "GET",
            "/api/v2/app/webapiVersion",
            ResponseTemplate::new(200).set_body_string("2.11.2"),
        ),
        (
            "GET",
            "/api/v2/torrents/info",
            ResponseTemplate::new(200).set_body_json(torrents),
        ),
        ("POST", REMOVE_PATH, ResponseTemplate::new(200)),
    ] {
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    server
}

struct Seeded {
    api_key: String,
    // The address that deletes each title, the film's with its files.
    titles: [String; 4],
}

async fn seed(db_path: &Path, library: &Path, qbit_uri: &str) -> Seeded {
    test_util::seed_at(db_path);
    let storage = Storage::open(db_path).await.expect("open seed db");
    let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
    boot_inputs::seed_boot_inputs(
        &storage,
        db_path,
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    boot_inputs::allow_private_egress(&storage, SEED_UNIX, |_row| {}).await;
    let client = storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            qbit_uri,
        ))
        .await
        .expect("the client")
        .id;

    let films = placement(&storage, MediaType::Movies, library).await;
    let deleted_film = film(&storage, films, 550, "Fight Club").await;
    let kept_film = film(&storage, films, 603, "The Matrix").await;
    let shows = placement(&storage, MediaType::Tv, library).await;
    let series = storage
        .series()
        .create(&test_util::new_series(81_189, "Breaking Bad", shows))
        .await
        .expect("a series")
        .id;
    let music = placement(&storage, MediaType::Music, library).await;
    let kept_artist = artist(&storage, music, "Moderat").await;
    let lone_album = album(&storage, kept_artist, "II").await;
    let deleted_artist = artist(&storage, music, "Pink Floyd").await;
    let first = album(&storage, deleted_artist, "Animals").await;
    let second = album(&storage, deleted_artist, "Meddle").await;

    for (kind, id, torrent) in [
        (GrabTargetKind::Movie, kept_film, SHARED_WITH_ANOTHER_FILM),
        (
            GrabTargetKind::Movie,
            deleted_film,
            SHARED_WITH_ANOTHER_FILM,
        ),
        (GrabTargetKind::Movie, deleted_film, FILM),
        (GrabTargetKind::Series, series, SERIES),
        (GrabTargetKind::Album, lone_album, ALBUM),
        (GrabTargetKind::Album, first, ARTISTS_FIRST_ALBUM),
        (GrabTargetKind::Album, second, ARTISTS_SECOND_ALBUM),
    ] {
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client: client,
                external_id: Some(info_hash(torrent)),
                media_target: Some(GrabTarget { kind, id }),
                ..test_util::new_grab(
                    &format!("rid-{torrent}"),
                    &format!("Release {torrent}"),
                    SEED_UNIX,
                )
            })
            .await
            .expect("an open grab");
    }
    storage.close().await;
    Seeded {
        api_key,
        titles: [
            format!("/api/movies/{deleted_film}?delete_files=true"),
            format!("/api/series/{series}"),
            format!("/api/albums/{lone_album}"),
            format!("/api/artists/{deleted_artist}"),
        ],
    }
}

async fn placement(storage: &Storage, media: MediaType, library: &Path) -> Placement {
    let root = library.join(media.as_str());
    std::fs::create_dir_all(&root).expect("mkdir a root folder");
    Placement::on_seeded_profile(storage, media, &root.to_string_lossy()).await
}

async fn film(storage: &Storage, placement: Placement, tmdb: u32, title: &str) -> i64 {
    storage
        .movies()
        .create(&test_util::new_movie(tmdb, title, placement))
        .await
        .expect("a film")
        .id
}

async fn artist(storage: &Storage, placement: Placement, name: &str) -> i64 {
    let metadata_profile = storage
        .metadata_profiles()
        .default_profile()
        .await
        .expect("the default metadata profile")
        .id;
    storage
        .artists()
        .create(&test_util::new_artist(name, placement, metadata_profile))
        .await
        .expect("an artist")
        .id
}

async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("an album")
        .id
}
