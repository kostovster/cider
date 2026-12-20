// The import is the binary's own background loop polling the daemon, never a
// test-side orchestrator. The daemons report the container paths they were
// captured with, and the stored client rows map the completed-downloads
// directory to the tempdir the test stages the job's files in. The library rows
// are seeded before spawn; a test that grabs by hand seeds them unmonitored, so
// no acquisition loop grabs ahead of it.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::collections::BTreeSet;
use std::fs::File;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use jiff::Timestamp;
use reqwest::StatusCode;
use serde_json::{Value, json};
use wiremock::MockServer;

use cider_common::cadence;
use cider_core::{
    ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, EpisodeHistoryKind, IndexerAuth,
    MediaType, MovieHistoryKind, ProfileLanguage, QualityProfile, QualityTier, SeriesStatus,
    TmdbId, TrackerKind, TvdbId,
};
use cider_storage::{
    NewDownloadClient, NewEpisode, NewIndexer, NewMovie, NewQualityProfile, NewRootFolder,
    NewSeason, NewSeries, Storage,
};
use cider_test_support::mocks::{
    EPISODE_NZB, FIXTURE_TITLE, FIXTURE_TMDB_ID, FIXTURE_YEAR, MOVIE_NZB, QBIT_INFO_HASH,
    newznab_mock, nzbget_client_row, nzbget_mock, qbittorrent_mock, sabnzbd_client_row,
    sabnzbd_mock, tmdb_mock, usenet_newznab_mock,
};
use cider_test_support::{ApiClient, Harness, HarnessBuilder};

const HMAC_KEY: &str = "e2e-usenet-import-hmac-key";
const CATEGORY: &str = "cider";
const SEED_UNIX: i64 = 978_307_200; // 2001-01-01T00:00:00Z
const USENET_INDEXER: &str = "usenet";
// The newznab category of an HD movie and of an HD TV episode.
const MOVIE_CATEGORY: u16 = 2040;
const TV_CATEGORY: u16 = 5040;

// The live one-file movie job the grab-gated SABnzbd mock completes.
const SAB_MOVIE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
const MOVIE_RELEASE: &str = "Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP";
const MOVIE_JOB_FILE: &str = "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
                              Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
const LANDED_MOVIE: &str = "Cider Good Movie (2024)/Cider Good Movie (2024) WEBDL-1080p.mkv";

// The handle of the one-episode job the grab-gated NZBGet mock completes.
// An NZBGet handle is the job id and the first 16 hex characters of the SHA-256
// of its `NZBFilename`.
const NZBGET_EPISODE_JOB: &str = "3:b229971d71c32687";
const EPISODE_RELEASE: &str = "Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP";
const EPISODE_JOB_FILE: &str = "cider/Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP/\
                                Cider.Long.Show.S01E01.1080p.WEB-DL.x264-GRP.mkv";
const LANDED_EPISODE: &str = "Cider Long Show/Season 01/Cider Long Show - S01E01 WEBDL-1080p.mkv";

const TORRENT_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";
const TORRENT_RELEASE: &str = "Fight.Club.1999.1080p.WEB-DL.x264-FLUX";
const NZB_RELEASE: &str = "Fight.Club.1999.1080p.BluRay.x264-GRP";

const EPISODE_BYTES: u64 = 1024;
// The movie import gates a file on whether it could hold the movie's runtime
// at the bitrate its 1080p name promises; the file is written sparse,
// so it costs an inode and no blocks.
const FEATURE_BYTES: u64 = 700 * 1024 * 1024;

#[tokio::test]
async fn a_sabnzbd_movie_grab_imports_a_one_file_job() {
    let tmdb = tmdb_mock().await;
    let indexer = usenet_newznab_mock(MOVIE_RELEASE, &MOVIE_CATEGORY.to_string(), MOVIE_NZB).await;
    let sab = sabnzbd_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let complete = builder.dir().join("sabnzbd-complete");
    let downloaded = complete.join(MOVIE_JOB_FILE);
    stage(&downloaded, FEATURE_BYTES);
    let staged = inode(&downloaded);
    let library = builder.dir().join("movies");
    std::fs::create_dir_all(&library).expect("mkdir movie library");

    let (api_key, movie_id) = {
        cider_storage::test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        let api_key = seed_boot_rows(&storage, builder.db_path()).await;
        seed_indexer(
            &storage,
            USENET_INDEXER,
            TrackerKind::Newznab,
            &indexer,
            MOVIE_CATEGORY,
        )
        .await;
        storage
            .download_clients()
            .create(&sabnzbd_client_row(&sab, &complete))
            .await
            .expect("store the SABnzbd client");
        let movie_id = seed_movie(
            &storage,
            &library,
            &MovieToSeed {
                title: "Cider Good Movie",
                year: 2024,
                tmdb: 900_001,
                monitored: false,
            },
        )
        .await;
        storage.close().await;
        (api_key, movie_id)
    };
    let Booted {
        mut harness,
        client,
    } = boot(builder, &tmdb, api_key).await;

    let release = search_movie(&client, movie_id, MOVIE_RELEASE).await;
    let grabbed = grab_movie(&client, movie_id, &release, USENET_INDEXER).await;
    daemon::await_event(
        &client,
        &format!("/api/movies/{movie_id}/history"),
        MovieHistoryKind::Imported.as_str(),
    )
    .await;

    assert_eq!(
        (SAB_MOVIE_JOB.to_owned(), 1, true),
        (
            grabbed,
            uploads_carrying(&sab, MOVIE_NZB).await,
            inode(&library.join(LANDED_MOVIE)) == staged,
        ),
        "the grab sends the feed's .nzb to SABnzbd, and the job it names lands as a hard link",
    );
    harness.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn an_nzbget_tv_grab_imports_its_episode() {
    let tmdb = tmdb_mock().await;
    let indexer = usenet_newznab_mock(EPISODE_RELEASE, &TV_CATEGORY.to_string(), EPISODE_NZB).await;
    let nzbget = nzbget_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let completed = builder.dir().join("nzbget-completed");
    let downloaded = completed.join(EPISODE_JOB_FILE);
    stage(&downloaded, EPISODE_BYTES);
    let staged = inode(&downloaded);
    let library = builder.dir().join("tv");
    std::fs::create_dir_all(&library).expect("mkdir tv library");

    let (api_key, series_id, episode_id) = {
        cider_storage::test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        let api_key = seed_boot_rows(&storage, builder.db_path()).await;
        seed_indexer(
            &storage,
            USENET_INDEXER,
            TrackerKind::Newznab,
            &indexer,
            TV_CATEGORY,
        )
        .await;
        storage
            .download_clients()
            .create(&nzbget_client_row(&nzbget, &completed))
            .await
            .expect("store the NZBGet client");
        let SeededEpisode {
            series_id,
            episode_id,
        } = seed_series(&storage, &library).await;
        storage.close().await;
        (api_key, series_id, episode_id)
    };
    let Booted {
        mut harness,
        client,
    } = boot(builder, &tmdb, api_key).await;

    let scope = format!("/api/series/{series_id}/episodes/{episode_id}");
    let search = client
        .post_json(&format!("{scope}/search"), &json!({}), StatusCode::OK)
        .await;
    let release = release_titled(&search["releases"], EPISODE_RELEASE);
    let grab = client
        .post_json(
            &format!("{scope}/grab"),
            &json!({
                "release_id": release["release_id"],
                "title": release["title"],
                "download_url": release["download_url"],
                "indexer": USENET_INDEXER,
            }),
            StatusCode::CREATED,
        )
        .await;
    daemon::await_event(
        &client,
        &format!("/api/series/{series_id}/history"),
        EpisodeHistoryKind::Imported.as_str(),
    )
    .await;

    assert_eq!(
        (Some(NZBGET_EPISODE_JOB), true),
        (
            grab["external_id"].as_str(),
            inode(&library.join(LANDED_EPISODE)) == staged,
        ),
        "the grab is the job NZBGet reports, and its episode lands as a hard link",
    );
    harness.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn a_magnet_goes_to_qbittorrent_and_an_nzb_to_sabnzbd() {
    let tmdb = tmdb_mock().await;
    let torrents = newznab_mock(TORRENT_MAGNET).await;
    let usenet = usenet_newznab_mock(NZB_RELEASE, &MOVIE_CATEGORY.to_string(), MOVIE_NZB).await;
    let sab = sabnzbd_mock().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let qbit = qbittorrent_mock(
        CATEGORY,
        TORRENT_RELEASE,
        &builder.dir().join("qbittorrent").to_string_lossy(),
    )
    .await;
    let library = builder.dir().join("movies");
    std::fs::create_dir_all(&library).expect("mkdir movie library");

    let (api_key, movie_id) = {
        cider_storage::test_util::seed_at(builder.db_path());
        let storage = Storage::open(builder.db_path())
            .await
            .expect("open seed db");
        let api_key = seed_boot_rows(&storage, builder.db_path()).await;
        seed_indexer(
            &storage,
            "torrents",
            TrackerKind::Torznab,
            &torrents,
            MOVIE_CATEGORY,
        )
        .await;
        seed_indexer(
            &storage,
            USENET_INDEXER,
            TrackerKind::Newznab,
            &usenet,
            MOVIE_CATEGORY,
        )
        .await;
        seed_qbittorrent(&storage, &qbit).await;
        storage
            .download_clients()
            .create(&sabnzbd_client_row(&sab, &builder.dir().join("sabnzbd")))
            .await
            .expect("store the SABnzbd client");
        let movie_id = seed_movie(
            &storage,
            &library,
            &MovieToSeed {
                monitored: false,
                ..FIGHT_CLUB
            },
        )
        .await;
        storage.close().await;
        (api_key, movie_id)
    };
    let Booted {
        mut harness,
        client,
    } = boot(builder, &tmdb, api_key).await;

    let magnet = search_movie(&client, movie_id, TORRENT_RELEASE).await;
    let nzb = search_movie(&client, movie_id, NZB_RELEASE).await;
    let torrent_handle = grab_movie(&client, movie_id, &magnet, "torrents").await;
    let nzb_handle = grab_movie(&client, movie_id, &nzb, USENET_INDEXER).await;

    assert_eq!(
        (QBIT_INFO_HASH.to_owned(), SAB_MOVIE_JOB.to_owned(), 1, 1),
        (
            torrent_handle,
            nzb_handle,
            qbit_adds_carrying(&qbit, TORRENT_MAGNET).await,
            uploads_carrying(&sab, MOVIE_NZB).await,
        ),
        "the magnet is added to qBittorrent and the .nzb uploaded to SABnzbd, each grab \
         answering with its own client's handle",
    );
    harness.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn a_usenet_only_release_with_no_usenet_client_is_not_grabbed() {
    // The only release is an .nzb and the only enabled client is
    // qBittorrent. The search passes it over before the pick: nothing is
    // grabbed, the .nzb is never fetched, and the movie's last search reads
    // no_capable_client rather than a failed grab.
    let tmdb = tmdb_mock().await;
    let usenet = usenet_newznab_mock(NZB_RELEASE, &MOVIE_CATEGORY.to_string(), MOVIE_NZB).await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let qbit = qbittorrent_mock(
        CATEGORY,
        TORRENT_RELEASE,
        &builder.dir().join("qbittorrent").to_string_lossy(),
    )
    .await;
    let library = builder.dir().join("movies");
    std::fs::create_dir_all(&library).expect("mkdir movie library");
    let db_path = builder.db_path().to_path_buf();

    let (api_key, movie_id) = {
        cider_storage::test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        let api_key = seed_boot_rows(&storage, builder.db_path()).await;
        seed_indexer(
            &storage,
            USENET_INDEXER,
            TrackerKind::Newznab,
            &usenet,
            MOVIE_CATEGORY,
        )
        .await;
        seed_qbittorrent(&storage, &qbit).await;
        let movie_id = seed_movie(
            &storage,
            &library,
            &MovieToSeed {
                monitored: true,
                ..FIGHT_CLUB
            },
        )
        .await;
        storage.close().await;
        (api_key, movie_id)
    };
    let Booted {
        mut harness,
        client,
    } = boot(builder, &tmdb, api_key).await;

    let summary = client
        .post_json(
            &format!("/api/movies/{movie_id}/search-missing"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    let acquisition = client
        .get_json(
            &format!("/api/movies/{movie_id}/acquisition"),
            StatusCode::OK,
        )
        .await;
    let nzb_fetches = requests_to(&usenet, "/getnzb/1.nzb").await;
    let torrent_adds = requests_to(&qbit, "/api/v2/torrents/add").await;
    harness.shutdown().await.expect("shutdown");
    let storage = Storage::open(&db_path).await.expect("reopen db");
    let grabs = storage.grab_history().list().await.expect("grab history");
    storage.close().await;

    assert_eq!(
        (Some(0), Some("no_capable_client"), Some(1), 0, 0, 0),
        (
            summary["grabbed"].as_u64(),
            acquisition["last_outcome"]["result"]["reason"].as_str(),
            acquisition["last_outcome"]["result"]["candidates"].as_u64(),
            grabs.len(),
            nzb_fetches,
            torrent_adds,
        ),
        "the .nzb no enabled client takes is passed over: no grab, no fetch, \
         no_capable_client: {acquisition}",
    );
}

async fn seed_qbittorrent(storage: &Storage, server: &MockServer) {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: server.uri(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            downloads_dir: None,
            enabled: true,
            created_at: SEED_UNIX,
        })
        .await
        .expect("store the qBittorrent client");
}

struct Booted {
    harness: Harness,
    client: ApiClient,
}

async fn boot(builder: HarnessBuilder, tmdb: &MockServer, api_key: String) -> Booted {
    let config = format!(
        "[metadata.tmdb]\nbase_url = \"{0}/3/\"\n\
         image_base_url = \"{0}/img/\"\n",
        tmdb.uri(),
    );
    let harness = builder
        .config(&config)
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    Booted {
        client: ApiClient::new(harness.addr(), api_key),
        harness,
    }
}

// The landing is a hard link of the job's file when it holds the staged inode,
// which outlives the job's own name once the import removes the download.
fn inode(path: &Path) -> u64 {
    std::fs::metadata(path).expect("the file exists").ino()
}

fn stage(path: &Path, bytes: u64) {
    std::fs::create_dir_all(path.parent().expect("a job folder")).expect("mkdir job folder");
    File::create(path)
        .expect("create the job's file")
        .set_len(bytes)
        .expect("size the job's file");
}

async fn search_movie(client: &ApiClient, movie_id: i64, title: &str) -> Value {
    let search = client
        .post_json(
            &format!("/api/movies/{movie_id}/search"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    release_titled(&search["releases"], title)
}

fn release_titled(releases: &Value, title: &str) -> Value {
    releases
        .as_array()
        .expect("releases array")
        .iter()
        .find(|release| release["title"] == title)
        .unwrap_or_else(|| panic!("a release titled {title} in {releases}"))
        .clone()
}

async fn grab_movie(client: &ApiClient, movie_id: i64, release: &Value, indexer: &str) -> String {
    let grab = client
        .post_json(
            &format!("/api/movies/{movie_id}/grab"),
            &json!({
                "release_id": release["release_id"],
                "title": release["title"],
                "download_url": release["download_url"],
                "indexer": indexer,
                "size_bytes": release["size_bytes"],
                "seeders": release["seeders"],
                "score_total": release["score"]["total"],
            }),
            StatusCode::CREATED,
        )
        .await;
    grab["external_id"]
        .as_str()
        .expect("the grab answers its client handle")
        .to_owned()
}

async fn uploads_carrying(server: &MockServer, nzb: &[u8]) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "mode" && value == "addfile")
                && request.body.windows(nzb.len()).any(|window| window == nzb)
        })
        .count()
}

async fn requests_to(server: &MockServer, path: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| request.url.path() == path)
        .count()
}

async fn qbit_adds_carrying(server: &MockServer, magnet: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| {
            request.url.path() == "/api/v2/torrents/add"
                && request
                    .body
                    .windows(magnet.len())
                    .any(|window| window == magnet.as_bytes())
        })
        .count()
}

// What every test's binary reads at boot: the api-key pepper and a TMDB key, an
// operator api-key (returned in plaintext), and the `webhooks_settings` row
// carrying the private-egress opt-in the loopback mocks need and the fastest
// import poll.
async fn seed_boot_rows(storage: &Storage, db_path: &Path) -> String {
    boot_inputs::seed_boot_inputs(storage, db_path, HMAC_KEY, &boot_inputs::tmdb_only()).await;
    let api_key = boot_inputs::seed_api_key(storage, HMAC_KEY).await;
    boot_inputs::allow_private_egress(storage, SEED_UNIX, |row| {
        row.import_poll_secs = cadence::IMPORT_POLL.floor();
    })
    .await;
    api_key
}

async fn seed_indexer(
    storage: &Storage,
    name: &str,
    kind: TrackerKind,
    server: &MockServer,
    category: u16,
) {
    storage
        .indexers()
        .create(&NewIndexer {
            name: name.to_owned(),
            kind,
            url: format!("{}/api", server.uri()),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: cider_storage::test_util::categories(&[category]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create indexer");
}

fn hd_profile(media_type: MediaType) -> QualityProfile {
    QualityProfile {
        name: format!("HD {}", media_type.as_str()),
        media_type,
        allowed: BTreeSet::from([QualityTier::WebDl1080p, QualityTier::BluRay1080p]),
        preferred_order: vec![QualityTier::WebDl1080p, QualityTier::BluRay1080p],
        upgrade_allowed: true,
        cutoff: QualityTier::WebDl1080p,
        language: ProfileLanguage::Any,
    }
}

struct Placement {
    root_folder_id: i64,
    quality_profile_id: i64,
}

async fn seed_placement(storage: &Storage, root: &Path, media_type: MediaType) -> Placement {
    let now = Timestamp::from_second(SEED_UNIX).expect("valid seed time");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root.to_string_lossy().into_owned(),
            media_type,
            created_at: now,
        })
        .await
        .expect("create root folder");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: hd_profile(media_type),
            created_at: now,
        })
        .await
        .expect("create profile");
    Placement {
        root_folder_id: root.id,
        quality_profile_id: profile.id,
    }
}

struct MovieToSeed {
    title: &'static str,
    year: u16,
    tmdb: u32,
    monitored: bool,
}

const FIGHT_CLUB: MovieToSeed = MovieToSeed {
    title: FIXTURE_TITLE,
    year: FIXTURE_YEAR,
    tmdb: FIXTURE_TMDB_ID,
    monitored: false,
};

async fn seed_movie(storage: &Storage, root: &Path, movie: &MovieToSeed) -> i64 {
    let placement = seed_placement(storage, root, MediaType::Movies).await;
    let at = |secs| Timestamp::from_second(secs).expect("valid seed time");
    storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(movie.tmdb).expect("tmdb id"),
            imdb_id: None,
            title: movie.title.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(movie.year),
            runtime_minutes: Some(120),
            overview: None,
            genres: vec![],
            poster_url: None,
            backdrop_url: None,
            monitored: movie.monitored,
            root_folder_id: placement.root_folder_id,
            quality_profile_id: placement.quality_profile_id,
            in_cinemas_at: None,
            digital_release_at: Some(at(SEED_UNIX)),
            physical_release_at: None,
            added_at: at(SEED_UNIX),
        })
        .await
        .expect("create movie")
        .id
}

struct SeededEpisode {
    series_id: i64,
    episode_id: i64,
}

async fn seed_series(storage: &Storage, root: &Path) -> SeededEpisode {
    let placement = seed_placement(storage, root, MediaType::Tv).await;
    let at = |secs| Timestamp::from_second(secs).expect("valid seed time");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(900_002_u32).expect("tvdb id"),
            tmdb_id: None,
            imdb_id: None,
            title: "Cider Long Show".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2024),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: placement.quality_profile_id,
            root_folder_id: placement.root_folder_id,
            path: None,
            added_at: at(SEED_UNIX),
        })
        .await
        .expect("create series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: false,
        })
        .await
        .expect("create season");
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(SEED_UNIX)),
            monitored: false,
        })
        .await
        .expect("create episode");
    SeededEpisode {
        series_id: series.id,
        episode_id: episode.id,
    }
}
