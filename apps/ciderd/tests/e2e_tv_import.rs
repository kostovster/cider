// Boots the **real `ciderd` binary** via `cider_test_support::Harness` against a temp-dir SQLite, with only the external boundaries mocked.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use jiff::Timestamp;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use cider_common::cadence;
use cider_core::{
    DownloadClientAuthKind, DownloadClientKind, EpisodeHistoryKind, MediaType, ProfileLanguage,
    QualityProfile, QualityTier, SeriesStatus, TvdbId,
};
use cider_storage::{
    NewDownloadClient, NewEpisode, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, Storage,
};
use cider_test_support::Harness;
use cider_test_support::file_grab_link::{FileTable, file_grab_links};
use cider_test_support::mocks::{
    qbittorrent_mock_preloaded, tmdb_mock, webhook_mock_on_private_ip,
};

const HMAC_KEY: &str = "e2e-tv-import-hmac-key";
const CATEGORY: &str = "cider";
const PACK_NAME: &str = "Breaking.Bad.S03.1080p.WEB-DL.x264-GROUP";
const EP7_FILE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv";
const EP8_FILE: &str = "Breaking.Bad.S03E08.1080p.WEB-DL.x264-GROUP.mkv";
const SERIES_TITLE: &str = "Breaking Bad";
const SERIES_TVDB: u32 = 81189;
const SERIES_YEAR: u16 = 2008;
const SEED_UNIX: i64 = 978_307_200; // 2001-01-01T00:00:00Z
const HOOK_PATH: &str = "/hook";
const SUBSCRIBER_NAME: &str = "e2e-tv-import-hook";
const SUBSCRIBER_FILTER: &str = "cider.media.*";
const IMPORTED_EVENT_TYPE: &str = "cider.media.imported.v1";

#[tokio::test]
async fn real_binary_imports_a_season_pack_and_delivers_episode_webhooks() {
    // External boundaries: a TMDB mock (only so the series-metadata provider
    // builds — import matches against the stored series, not a live lookup) and
    // the LAN webhook subscriber the SSRF-revalidating bus can deliver to.
    let tmdb = tmdb_mock().await;
    let (webhook, webhook_url) = webhook_mock_on_private_ip(HOOK_PATH).await;

    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");

    // Stage the completed season-pack download on disk: two episode files under
    // one save dir, plus an empty library root the import hardlinks into.
    let save_dir = builder.dir().join("downloads").join(PACK_NAME);
    std::fs::create_dir_all(&save_dir).expect("mkdir save dir");
    let ep7_source = save_dir.join(EP7_FILE);
    let ep8_source = save_dir.join(EP8_FILE);
    std::fs::write(&ep7_source, b"breaking bad s03e07 bytes").expect("write e7");
    std::fs::write(&ep8_source, b"breaking bad s03e08 bytes").expect("write e8");
    let library_root = builder.dir().join("tv-library");
    std::fs::create_dir_all(&library_root).expect("mkdir library root");

    // The qBittorrent mock reports this completed download once polled, with its
    // save path pointing at the staged season-pack directory.
    let qbit = qbittorrent_mock_preloaded(CATEGORY, PACK_NAME, &save_dir.to_string_lossy()).await;

    // The SQLite path the binary will open — captured before `spawn` consumes
    // the builder, so the assertions can reopen it (SQLite WAL allows a
    // concurrent reader) while the binary runs.
    let db_path = builder.db_path().to_path_buf();

    // Seed the rows the binary reads at startup (the library, the download
    // client, the webhook subscriber, the api-key), then close the pool.
    let (api_key, series_id) = {
        cider_storage::test_util::seed_at(&db_path);
        let storage = Storage::open(&db_path).await.expect("open seed db");
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        boot_inputs::seed_boot_inputs(&storage, &db_path, HMAC_KEY, &boot_inputs::tmdb_only())
            .await;
        let series_id = seed_library(&storage, &library_root.to_string_lossy(), &qbit.uri()).await;
        boot_inputs::seed_subscriber(
            &storage,
            SUBSCRIBER_NAME,
            SUBSCRIBER_FILTER,
            &webhook_url,
            SEED_UNIX,
        )
        .await;
        // The fastest import poll the loop's read-side clamp accepts. The
        // preloaded download normally imports on the loop's first tick, but a
        // tick that fails transiently otherwise costs the row's shipped 15s
        // poll before the retry, against `await_imported_events`'s 25s bound.
        boot_inputs::allow_private_egress(&storage, SEED_UNIX, |row| {
            row.import_poll_secs = cadence::IMPORT_POLL.floor();
        })
        .await;
        storage.close().await;
        (api_key, series_id)
    };
    let _ = api_key; // No TV HTTP routes in part 1; the key seed exercises boot.

    let harness = builder
        .config(&binary_config(&tmdb.uri()))
        .spawn()
        .await
        .expect("ciderd boots and serves health");

    // The TV import loop imports both episode files. Poll the webhook subscriber
    // until both `cider.media.imported.v1` CloudEvents arrive (the import-done
    // signal, since part 1 has no TV history HTTP route).
    let envelopes = await_imported_events(&webhook, 2).await;

    // Both files landed as hardlinks at the Sonarr-standard target paths.
    let ep7_dest = library_root
        .join(SERIES_TITLE)
        .join("Season 03")
        .join("Breaking Bad - S03E07 - Episode 7 WEBDL-1080p.mkv");
    let ep8_dest = library_root
        .join(SERIES_TITLE)
        .join("Season 03")
        .join("Breaking Bad - S03E08 - Episode 8 WEBDL-1080p.mkv");
    assert!(ep7_dest.exists(), "E07 landed: {ep7_dest:?}");
    assert!(ep8_dest.exists(), "E08 landed: {ep8_dest:?}");
    daemon::assert_hardlinked(&ep7_source, &ep7_dest);
    daemon::assert_hardlinked(&ep8_source, &ep8_dest);

    // Two episode_file rows + an Imported history row per episode (read back by
    // reopening the DB — SQLite WAL allows a concurrent reader).
    assert_episode_files_record_no_grab(&db_path).await;
    assert_storage_rows(db_path, series_id).await;

    // The delivered CloudEvents carry the TV scope: `series/<id>/S03Exx`.
    assert_episode_event_subjects(&envelopes, series_id);

    let mut harness = harness;
    harness.shutdown().await.expect("shutdown");
}

// The webhook worker count, `allow_private` and the loop cadences come from the
// `webhooks_settings` row, never from here: see `boot_inputs::allow_private_egress`.
fn binary_config(tmdb_uri: &str) -> String {
    format!(
        "[metadata.tmdb]\nbase_url = \"{tmdb_uri}/3/\"\n\
         image_base_url = \"{tmdb_uri}/img/\"\n",
    )
}

async fn await_imported_events(webhook: &wiremock::MockServer, count: usize) -> Vec<Value> {
    // The boot tick imports the preloaded pack; this is five import-poll ticks.
    daemon::eventually(
        Duration::from_secs(25),
        Duration::from_millis(200),
        async || {
            let received = webhook
                .received_requests()
                .await
                .expect("request recording is enabled");
            let imported: Vec<Value> = received
                .iter()
                .filter_map(|req| {
                    let body: Value = serde_json::from_slice(&req.body).ok()?;
                    (body["type"] == IMPORTED_EVENT_TYPE).then_some(body)
                })
                .collect();
            if imported.len() >= count {
                Ok(imported)
            } else {
                Err(format!(
                    "the tv import loop did not deliver {count} imported events within 25s (got {})",
                    imported.len(),
                ))
            }
        },
    )
    .await
}

async fn assert_storage_rows(db_path: std::path::PathBuf, series_id: i64) {
    let storage = Storage::open(&db_path)
        .await
        .expect("reopen db for assertions");
    let seasons = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons");
    let season = seasons
        .into_iter()
        .find(|row| row.number == 3)
        .expect("season 3 present");
    for number in [7_u16, 8] {
        let episode = storage
            .episodes()
            .by_season_and_number(season.id, number)
            .await
            .expect("episode lookup")
            .expect("episode present");
        let files = storage
            .episode_files()
            .for_episode(episode.id)
            .await
            .expect("files");
        assert_eq!(
            1,
            files.len(),
            "S03E{number:02} has exactly one imported file",
        );
        assert_eq!(Some(QualityTier::WebDl1080p), files[0].quality);
        let history = storage
            .episode_history()
            .by_episode(episode.id)
            .await
            .expect("history");
        assert!(
            history
                .iter()
                .any(|row| row.kind == EpisodeHistoryKind::Imported),
            "S03E{number:02} has an Imported history row: {history:?}",
        );
    }
    storage.close().await;
}

// The pack was never grabbed by cider, and an untargeted download links nothing.
async fn assert_episode_files_record_no_grab(db_path: &Path) {
    let storage = Storage::open(db_path)
        .await
        .expect("reopen db for assertions");
    let links = file_grab_links(&storage, FileTable::Episode).await;
    storage.close().await;
    let now = Timestamp::now().as_second();

    assert_eq!(
        vec![(None, true); 2],
        links
            .into_iter()
            .map(|link| (link.grab_id, (SEED_UNIX..=now).contains(&link.stamped_at)))
            .collect::<Vec<_>>(),
        "an untargeted pack's episode file rows are stored unlinked",
    );
}

fn assert_episode_event_subjects(envelopes: &[Value], series_id: i64) {
    let subjects: Vec<&str> = envelopes
        .iter()
        .map(|env| env["subject"].as_str().expect("subject"))
        .collect();
    assert!(
        subjects.contains(&format!("series/{series_id}/S03E07").as_str()),
        "an event scopes to S03E07: {subjects:?}",
    );
    assert!(
        subjects.contains(&format!("series/{series_id}/S03E08").as_str()),
        "an event scopes to S03E08: {subjects:?}",
    );
    // The typed payload carries the series id, season, and quality string.
    let any = &envelopes[0];
    assert_eq!(
        series_id,
        any["data"]["series_id"].as_i64().expect("series_id")
    );
    assert_eq!(3, any["data"]["season"].as_i64().expect("season"));
    assert_eq!(
        "WebDl1080p",
        any["data"]["file"]["quality"]
            .as_str()
            .expect("file.quality"),
    );
}

async fn seed_library(storage: &Storage, root_path: &str, qbit_uri: &str) -> i64 {
    let now = Timestamp::from_second(SEED_UNIX).expect("valid seed time");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Tv,
            created_at: now,
        })
        .await
        .expect("create root folder");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: hd_profile(),
            created_at: now,
        })
        .await
        .expect("create profile");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(SERIES_TVDB).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: SERIES_TITLE.to_owned(),
            original_title: None,
            original_language: None,
            year: Some(SERIES_YEAR),
            status: SeriesStatus::Ended,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: now,
        })
        .await
        .expect("create series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 3,
            monitored: true,
        })
        .await
        .expect("create season");
    for number in [7_u16, 8] {
        storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: Some(number),
                title: Some(format!("Episode {number}")),
                aired_at: Some(now),
                monitored: true,
            })
            .await
            .expect("create episode");
    }
    storage
        .download_clients()
        .create(&NewDownloadClient {
            downloads_dir: None,
            name: "qbit".to_owned(),
            kind: DownloadClientKind::Qbittorrent,
            url: qbit_uri.to_owned(),
            auth_kind: DownloadClientAuthKind::Subnet,
            username: None,
            password: None,
            path_mappings: Vec::new(),
            enabled: true,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create download client");
    series.id
}

fn hd_profile() -> QualityProfile {
    QualityProfile {
        name: "HD".to_owned(),
        media_type: MediaType::Tv,
        allowed: std::collections::BTreeSet::from([
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl720p,
        ]),
        preferred_order: vec![
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        upgrade_allowed: true,
        cutoff: QualityTier::BluRay1080p,
        language: ProfileLanguage::Any,
    }
}
