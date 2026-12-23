use std::path::Path;

use cider_common::settings_validation::EgressPolicy;
use cider_core::{GrabStatus, MediaType, QualityProfile, QualityTier};
use cider_download::{TransferFailures, TransferOutcome};
use cider_search::{AdapterCache, QueueItemView, QueueStateView, SearchService};
use cider_storage::test_util::{self, Placement};
use cider_storage::{
    GrabRecord, GrabTarget, GrabbedBy, NewDownloadClient, NewEpisode, NewGrab, NewMovie,
    NewQualityProfile, NewRootFolder, NewSeason, NewSeries, Storage,
};
use jiff::Timestamp;
use tempfile::TempDir;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::SearchWakes;

use super::{
    DownloadClientKind, MissingSince, PassClock, ReconcileConfig, client_index,
    reconcile_open_grabs, reconcile_queue, reconcile_tick,
};

mod gone_titles;
mod item_grabs;
mod refused_downloads;
mod retirement;
mod soulseek;
mod stall_clock;
mod unread_clients;
mod usenet_jobs;
mod verdicts;

const STALL_TTL_SECS: i64 = 3_600;
const REMOVAL_GRACE_SECS: i64 = 7_200;
const SOULSEEK_REMOVAL_GRACE_SECS: i64 = 21_600;
const BATCH: &str = "slsk://peer/Album";
const BATCH_FILE: &[u8] = b"audio";
const NOW: i64 = 1_000_000;
// A process start far enough in the past that the process-start floor never rescues a stale progress timestamp.
const STARTED_LONG_AGO: i64 = NOW - STALL_TTL_SECS * 100;

fn config() -> ReconcileConfig {
    ReconcileConfig {
        stall_ttl_secs: STALL_TTL_SECS,
        removal_grace_secs: REMOVAL_GRACE_SECS,
        soulseek_removal_grace_secs: SOULSEEK_REMOVAL_GRACE_SECS,
        remove_failed_from_client: true,
    }
}

fn grab(external_id: Option<&str>, grabbed_at: i64, last_progress_at: Option<i64>) -> GrabRecord {
    GrabRecord {
        id: 1,
        release_id: "rid-1".to_owned(),
        title: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
        indexer: None,
        download_client: 1,
        external_id: external_id.map(ToOwned::to_owned),
        target: None,
        media_target: None,
        by: GrabbedBy::Cider,
        status: GrabStatus::Grabbed,
        grabbed_at,
        last_progress_at,
        last_waiting_at: None,
        failure_reason: None,
    }
}

fn queue_item(state: QueueStateView, progress: f32) -> QueueItemView {
    QueueItemView {
        id: "hash-1".to_owned(),
        client_id: 1,
        name: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
        client: "qbittorrent".to_owned(),
        category: "movies".to_owned(),
        progress,
        state,
        size_bytes: 100,
        downloaded_bytes: 50,
        speed_bytes_per_sec: 0,
        eta_secs: None,
        save_path: "/data".to_owned(),
        movie_id: None,
        series_id: None,
        poster_url: None,
        album_id: None,
        artist_id: None,
        title: None,
        artist: None,
    }
}

const fn long_running(now: Timestamp, missing_since: &MissingSince) -> PassClock<'_> {
    PassClock {
        now,
        started_at: STARTED_LONG_AGO,
        missing_since,
    }
}

fn missing_since_grabbed(grabs: &[GrabRecord]) -> MissingSince {
    MissingSince(
        grabs
            .iter()
            .map(|grab| (grab.id, grab.grabbed_at))
            .collect(),
    )
}

fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(NOW + secs).expect("timestamp")
}

async fn seed_open_grab(storage: &Storage, external_id: &str, grabbed_at: i64) {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(external_id.to_owned()),
            ..test_util::new_grab(
                &format!("rid-{external_id}"),
                "The.Matrix.1999.1080p.WEB-DL",
                grabbed_at,
            )
        })
        .await
        .expect("seed grab");
}

fn item_for(external_id: &str, state: QueueStateView) -> QueueItemView {
    QueueItemView {
        id: external_id.to_owned(),
        ..queue_item(state, 0.4)
    }
}

async fn pass_at(storage: &Storage, items: &[QueueItemView], now: Timestamp) {
    let grabs = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    reconcile_open_grabs(
        storage,
        &SearchService::new(storage, AdapterCache::default()),
        items,
        &grabs,
        &client_index(&[]),
        &ReconcileConfig {
            remove_failed_from_client: false,
            ..config()
        },
        long_running(now, &MissingSince::default()),
    )
    .await;
}

// A pass over `grabs` against the stored clients, read now, with no download
// read missing before; what other modules' tests drive the reconciler with.
pub async fn open_grabs_pass(
    storage: &Storage,
    search: &SearchService<'_>,
    items: &[QueueItemView],
    grabs: &[GrabRecord],
    config: &ReconcileConfig,
    started_at: i64,
) {
    let clients = storage
        .download_clients()
        .list()
        .await
        .map(|records| client_index(&records))
        .expect("the test storage lists its download clients");
    reconcile_open_grabs(
        storage,
        search,
        items,
        grabs,
        &clients,
        config,
        PassClock {
            now: Timestamp::now(),
            started_at,
            missing_since: &MissingSince::default(),
        },
    )
    .await;
}

async fn failure_reason_of(storage: &Storage, external_id: &str) -> Option<String> {
    storage
        .grab_history()
        .by_external_id(external_id)
        .await
        .expect("grab lookup")
        .expect("grab row")
        .failure_reason
}

async fn open_grab_of(storage: &Storage, target: GrabTarget, handle: &str) -> GrabRecord {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.to_owned()),
            media_target: Some(target),
            ..test_util::new_grab(&format!("rid-{handle}"), "Gone.Title.2024.1080p", NOW)
        })
        .await
        .expect("insert grab")
}

async fn seed_movie(storage: &Storage) -> i64 {
    seed_movie_rooted(storage, "/data/movies").await
}

async fn seed_movie_rooted(storage: &Storage, root_path: &str) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile(
            "P-movies",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            ..test_util::new_movie(603, "The Matrix", placement)
        })
        .await
        .expect("movie")
        .id
}

async fn seed_series(storage: &Storage, tvdb: u32) -> (i64, i64) {
    let placement = Placement::seed(
        storage,
        &format!("/data/tv-{tvdb}"),
        test_util::quality_profile(
            &format!("P-{tvdb}"),
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2020),
            ..test_util::new_series(tvdb, "Series", placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    let episode = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(Timestamp::from_second(100).expect("ts")),
            monitored: true,
        })
        .await
        .expect("episode");
    (series.id, episode.id)
}

async fn grab_status(storage: &Storage, client: i64) -> GrabStatus {
    storage
        .grab_history()
        .by_client_handle(client, BATCH)
        .await
        .expect("grab lookup")
        .expect("grab row")
        .status
}

async fn seed_album_with_a_track(storage: &Storage) -> i64 {
    let created_at = Timestamp::from_second(1).expect("ts");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at,
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                upgrade_allowed: false,
                ..test_util::quality_profile(
                    "P-music",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                )
            },
            created_at,
        })
        .await
        .expect("profile");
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
        .create(&test_util::new_artist(
            "Artist",
            Placement {
                root_folder_id: root.id,
                quality_profile_id: profile.id,
            },
            metadata,
        ))
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: cider_core::ReleaseType::Album,
            released_at: Some(created_at),
            monitored: true,
        })
        .await
        .expect("album");
    storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Song".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    album.id
}

async fn tick(storage: &Storage, started_at: i64) {
    tick_waking(storage, started_at, &SearchWakes::default()).await;
}

async fn tick_waking(storage: &Storage, started_at: i64, wakes: &SearchWakes) {
    reconcile_tick(
        storage,
        &AdapterCache::with_policy(EgressPolicy::new(true)),
        &config(),
        started_at,
        &mut MissingSince::default(),
        wakes,
    )
    .await;
}

async fn tick_long_missing(storage: &Storage) {
    let grabs = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    reconcile_tick(
        storage,
        &AdapterCache::with_policy(EgressPolicy::new(true)),
        &config(),
        STARTED_LONG_AGO,
        &mut missing_since_grabbed(&grabs),
        &SearchWakes::default(),
    )
    .await;
}

#[derive(Debug, PartialEq, Eq)]
struct GrabState {
    status: GrabStatus,
    blocklisted: bool,
}

async fn grab_state(storage: &Storage, external_id: &str) -> GrabState {
    let grab = storage
        .grab_history()
        .by_external_id(external_id)
        .await
        .expect("grab lookup")
        .expect("grab row");
    let blocklisted = storage
        .blocklist()
        .release_ids()
        .await
        .expect("release_ids")
        .contains(&grab.release_id);
    GrabState {
        status: grab.status,
        blocklisted,
    }
}

fn left_open() -> GrabState {
    GrabState {
        status: GrabStatus::Grabbed,
        blocklisted: false,
    }
}

fn retired_blocklisted() -> GrabState {
    GrabState {
        status: GrabStatus::Failed,
        blocklisted: true,
    }
}

fn retired_unblocklisted() -> GrabState {
    GrabState {
        status: GrabStatus::Failed,
        blocklisted: false,
    }
}

async fn seed_download_client(
    storage: &Storage,
    kind: DownloadClientKind,
    server: &MockServer,
    downloads_dir: Option<&Path>,
) -> i64 {
    storage
        .download_clients()
        .create(&NewDownloadClient {
            downloads_dir: downloads_dir.map(|dir| dir.to_str().expect("utf-8 tempdir").to_owned()),
            ..test_util::new_download_client(kind.as_str(), kind, &server.uri())
        })
        .await
        .expect("seed download client")
        .id
}

async fn seed_grab(storage: &Storage, download_client: i64, external_id: &str, status: GrabStatus) {
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client,
            external_id: Some(external_id.to_owned()),
            status,
            ..test_util::new_grab(&format!("rid-{external_id}"), "Artist - Album", NOW)
        })
        .await
        .expect("seed grab");
}

// Serve [`BATCH`] from slskd `server` — one completed and one errored file, so the batch aggregates `Errored`.
async fn mount_batch(server: &MockServer, removals: u64) {
    Mock::given(method("GET"))
        .and(path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [{"directory": "Album", "files": [
                {"id": "f1", "filename": "Album\\01.flac", "state": "Completed, Succeeded",
                 "size": BATCH_FILE.len(), "bytesTransferred": BATCH_FILE.len()},
                {"id": "f2", "filename": "Album\\02.flac", "state": "Completed, Errored",
                 "size": BATCH_FILE.len(), "bytesTransferred": 0}
            ]}]}
        ])))
        .expect(removals)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v0/events"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "timestamp": "2026-11-21T10:42:00",
                "type": "DownloadFileComplete",
                "data": serde_json::json!({
                    "localFilename": "/downloads/Album/01.flac",
                    "transfer": {"id": "f1"},
                })
                .to_string(),
            }])),
        )
        .mount(server)
        .await;
    for id in ["f1", "f2"] {
        for remove in ["false", "true"] {
            Mock::given(method("DELETE"))
                .and(path(format!("/api/v0/transfers/downloads/peer/{id}")))
                .and(query_param("remove", remove))
                .respond_with(ResponseTemplate::new(204))
                .expect(removals)
                .mount(server)
                .await;
        }
    }
}

fn downloads_with_the_batch_file() -> TempDir {
    let downloads = TempDir::new().expect("downloads dir");
    std::fs::create_dir(downloads.path().join("Album")).expect("album folder");
    std::fs::write(downloads.path().join("Album/01.flac"), BATCH_FILE).expect("completed file");
    downloads
}

fn item_on(client_id: i64, external_id: &str, state: QueueStateView) -> QueueItemView {
    QueueItemView {
        client_id,
        id: external_id.to_owned(),
        ..queue_item(state, 0.5)
    }
}

fn errored() -> QueueStateView {
    undelivered(&[TransferOutcome::Rejected])
}

fn undelivered(outcomes: &[TransferOutcome]) -> QueueStateView {
    QueueStateView::from(&cider_download::QueueState::Undelivered {
        failures: TransferFailures::of(outcomes.iter().copied())
            .expect("a file that did not transfer"),
    })
}

async fn reconcile_items(storage: &Storage, items: &[QueueItemView], config: &ReconcileConfig) {
    let search = SearchService::new(storage, AdapterCache::with_policy(EgressPolicy::new(true)));
    let grabs = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    let records = storage
        .download_clients()
        .list()
        .await
        .expect("download clients");
    reconcile_queue(
        storage,
        &search,
        items,
        &grabs,
        &client_index(&records),
        config,
        long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
    )
    .await;
}
