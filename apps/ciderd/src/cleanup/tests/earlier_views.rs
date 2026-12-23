use cider_api::{CleanupEpisode, CleanupReport};
use cider_core::{EpisodeHistoryKind, MovieHistoryKind, QualityTier};
use cider_events::NoopLibraryPublisher;
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{CleanupSettings, NewEpisodeHistory, NewMovieHistory, Storage};
use jiff::Timestamp;
use tempfile::TempDir;
use wiremock::MockServer;

use super::super::resolve_policy;
use super::{
    EPISODE_KEY, FRIEND, MOVIE_KEY, OWNER, SIBLING_EPISODE_KEY, days_ago, event_bus, mount_plex,
    mount_sibling_episode, mounted_accounts, plex_for, policy, run_once, seed_movie,
    seed_movie_row, seed_series, settings_row, watch_accounts, watched_by_quorum,
};

const FIRST_ACQUIRED_DAYS_AGO: i64 = 60;
const FIRST_WATCHED_DAYS_AGO: i64 = 40;
const DELETED_DAYS_AGO: i64 = 30;
const READDED_DAYS_AGO: i64 = 25;
const REACQUIRED_DAYS_AGO: i64 = 20;
const REWATCHED_DAYS_AGO: i64 = 10;

// Plex keeps an item's rating key across a file replacement, so its history
// mixes views of the file cider holds now with views of files that are gone.
// A view from before the item was deleted and acquired again is a view of
// something the household removed; it must not delete the fresh copy (and,
// for an episode, unmonitor it) behind the operator's back. An upgrade or an
// in-place adoption is not a deletion: the household did watch that episode
// or movie, and those views keep counting.

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_kept_on_views_from_before_the_deletion() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "the re-downloaded episode must survive: every qualifying view predates the \
             deletion its re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_kept_when_one_of_two_accounts_rewatched() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;
    let two_accounts = resolve_policy(
        &CleanupSettings {
            report_only: false,
            watch_accounts: watch_accounts(&[(OWNER, "owner"), (FRIEND, "friend")]),
            ..settings_row()
        },
        None,
    );

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &two_accounts,
    )
    .await;

    assert!(
        redownloaded.exists(),
        "a two-account household needs both watches of the re-downloaded file; the owner's \
             view predates the deletion and must not complete the quorum",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_cleaned_once_the_quorum_rewatches_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, days_ago(REWATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !redownloaded.exists(),
        "the quorum watched the re-downloaded file past the margin, so it is cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownload_rewatched_inside_the_margin_is_held_back() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    let just_now = Timestamp::now().as_second() - 3_600;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, just_now),
                (FRIEND, just_now),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "a rewatch an hour ago is inside the 48h margin, so the file stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_upgraded_episode_is_still_cleaned_on_views_of_the_file_it_replaced() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    download_episode(
        &storage,
        &dir,
        e1,
        "s01e01.720p.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    let upgraded = download_episode(
        &storage,
        &dir,
        e1,
        "s01e01.1080p.mkv",
        EpisodeHistoryKind::Upgraded,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !upgraded.exists(),
        "an upgrade does not reset the watch state: the quorum watched this episode",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_episode_is_still_cleaned_on_views_from_before_the_adoption() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    let adopted = land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.on-disk.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !adopted.exists(),
        "adoption is not a deletion: the quorum watched the very file the scan adopted",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_placed_again_after_an_out_of_band_delete_is_kept_on_views_from_before_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.first.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    episode_file_deleted_out_of_band(&storage, e1, days_ago(DELETED_DAYS_AGO)).await;
    let placed = land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.again.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        placed.exists(),
        "the file placed after the out-of-band delete must survive: every qualifying view \
             predates the delete the sweep recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_readded_after_cleanup_is_kept_on_views_from_before_the_deletion() {
    let TestStorage { storage, dir } = storage().await;
    let readded = movie_readded_after_cleanup(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        readded.exists(),
        "the re-added movie must survive: every qualifying view predates the deletion its \
             re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_readded_after_cleanup_is_cleaned_once_the_quorum_rewatches_it() {
    let TestStorage { storage, dir } = storage().await;
    let readded = movie_readded_after_cleanup(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, days_ago(REWATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !readded.exists(),
        "the quorum watched the re-added movie past the margin, so it is cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_redownloaded_after_a_file_delete_is_kept_on_views_from_before_it() {
    let TestStorage { storage, dir } = storage().await;
    let movie_id = seed_movie_row(&storage, &dir, days_ago(FIRST_ACQUIRED_DAYS_AGO + 1)).await;
    download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.first.mkv",
        MovieHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    delete_movie_files(&storage, movie_id, days_ago(DELETED_DAYS_AGO)).await;
    let redownloaded = download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.again.mkv",
        MovieHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "the re-downloaded movie must survive: every qualifying view predates the file \
             delete its re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_upgraded_movie_is_still_cleaned_on_views_of_the_file_it_replaced() {
    let TestStorage { storage, dir } = storage().await;
    let movie_id = seed_movie_row(&storage, &dir, days_ago(FIRST_ACQUIRED_DAYS_AGO + 1)).await;
    download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.720p.mkv",
        MovieHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    let upgraded = download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.1080p.mkv",
        MovieHistoryKind::Upgraded,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !upgraded.exists(),
        "an upgrade does not reset the watch state: the quorum watched this movie",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_movie_is_still_cleaned_on_views_from_before_the_adoption() {
    let TestStorage { storage, dir } = storage().await;
    // The scan adds the movie and adopts its file in the same pass, at the
    // same instant, so the row is exactly as new as a re-added one.
    let adopted_at = days_ago(REACQUIRED_DAYS_AGO);
    let movie_id = seed_movie_row(&storage, &dir, adopted_at).await;
    let adopted = land_movie_file(
        &storage,
        &dir,
        movie_id,
        "matrix.on-disk.mkv",
        MovieHistoryKind::Imported,
        QualityTier::Unknown,
        adopted_at,
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !adopted.exists(),
        "adoption is not a deletion: the quorum watched the very file the scan adopted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_remonitored_episode_stays_monitored_on_views_from_before_its_cleanup() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    episode_remonitored_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(
        episode.monitored,
        "the operator's re-monitor must survive while the re-download is pending: every \
             qualifying view predates the deletion",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_unreadable_history_skips_the_item_instead_of_deleting_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    cider_test_support::drop_table(&storage, "movie_history").await;
    cider_test_support::drop_table(&storage, "episode_history").await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: Vec::new(),
            accounts: mounted_accounts(),
            skipped: 2,
            reason: None,
        },
        report,
        "the movie and the episode are both skipped and nothing is planned, while the \
             sweep itself completes",
    );
    assert!(movie_path.exists(), "the movie file stays on disk");
    assert!(episode_path.exists(), "the episode file stays on disk");
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(episode.monitored, "a skipped episode stays monitored");
    storage.close().await;
}

#[tokio::test]
async fn a_pack_shared_with_a_sibling_watched_only_before_its_cleanup_stays_on_disk() {
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, e2, _seeded) = seed_series(&storage, &dir).await;
    episode_remonitored_after_cleanup(&storage, &dir, e1).await;
    let pack_path =
        land_season_pack(&storage, &dir, &[e1, e2], days_ago(REACQUIRED_DAYS_AGO)).await;
    let server = MockServer::start().await;
    // The quorum watched E01 only before its cleanup, and E02 from the pack.
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(REWATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(REWATCHED_DAYS_AGO) }
        ]),
    )
    .await;
    mount_sibling_episode(&server).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: vec![CleanupEpisode {
                series_id,
                series_title: "The Show".to_owned(),
                season: 1,
                episode: 2,
                file_deleted: false,
                bytes: 0,
            }],
            accounts: mounted_accounts(),
            skipped: 0,
            reason: None,
        },
        report,
        "only E02 is planned, and the pack it shares with E01 is not deleted",
    );
    assert!(
        pack_path.exists(),
        "the pack still backs E01, which the quorum has not watched since, so it stays on disk",
    );
    let first = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("E01")
        .expect("present");
    assert!(first.monitored, "E01 stays monitored");
    let second = storage
        .episodes()
        .by_id(e2)
        .await
        .expect("E02")
        .expect("present");
    assert!(
        !second.monitored,
        "E02, watched from the pack, is unmonitored"
    );
    storage.close().await;
}

fn views(rating_key: &str, kind: &str, watches: &[(i64, i64)]) -> serde_json::Value {
    watches
        .iter()
        .map(|&(account, viewed_at)| {
            serde_json::json!({
                "ratingKey": rating_key, "type": kind,
                "accountID": account, "viewedAt": viewed_at
            })
        })
        .collect()
}

// `seed_series` lands E01's fixture file with no history behind it; a timeline scenario starts from a file-less episode instead.
async fn clear_seeded_episode_files(storage: &Storage, episode_id: i64) {
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("seeded files") {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear seeded file");
    }
}

async fn land_episode_file(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
    name: &str,
    kind: EpisodeHistoryKind,
    quality: Option<QualityTier>,
    landed_at: i64,
) -> std::path::PathBuf {
    let files = storage.episode_files();
    if kind == EpisodeHistoryKind::Upgraded {
        for previous in files.for_episode(episode_id).await.expect("current files") {
            files
                .delete_recorded(previous.id, &previous.path, previous.grab_id, &[], None)
                .await
                .expect("supersede file");
        }
    }
    let path = dir.path().join(name);
    std::fs::write(&path, b"episode").expect("write episode file");
    let path_text = path.to_string_lossy().into_owned();
    let file = files
        .create(&cider_storage::test_util::episode_file(
            path_text.clone(),
            7,
            quality,
            None,
            at(landed_at),
        ))
        .await
        .expect("episode file");
    files.attach(file.id, &[episode_id]).await.expect("attach");
    record_episode_event(storage, episode_id, kind, Some(path_text), landed_at).await;
    path
}

async fn download_episode(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
    name: &str,
    kind: EpisodeHistoryKind,
    landed_at: i64,
) -> std::path::PathBuf {
    record_episode_event(
        storage,
        episode_id,
        EpisodeHistoryKind::Grabbed,
        Some(name.to_owned()),
        landed_at - 3_600,
    )
    .await;
    land_episode_file(
        storage,
        dir,
        episode_id,
        name,
        kind,
        Some(QualityTier::WebDl1080p),
        landed_at,
    )
    .await
}

async fn record_episode_event(
    storage: &Storage,
    episode_id: i64,
    kind: EpisodeHistoryKind,
    release_title: Option<String>,
    occurred_at: i64,
) {
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind,
            release_title,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(occurred_at),
        })
        .await
        .expect("episode history");
}

async fn clean_episode_files(storage: &Storage, episode_id: i64, cleaned_at: i64) {
    storage
        .episodes()
        .set_monitored(episode_id, false)
        .await
        .expect("unmonitor");
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove episode file");
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("delete file row");
    }
    record_episode_event(
        storage,
        episode_id,
        EpisodeHistoryKind::Deleted,
        None,
        cleaned_at,
    )
    .await;
}

async fn episode_file_deleted_out_of_band(storage: &Storage, episode_id: i64, retired_at: i64) {
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove episode file");
        files
            .delete_vanished(file.id, &file.path, at(retired_at))
            .await
            .expect("retire the file row");
    }
}

async fn episode_remonitored_after_cleanup(storage: &Storage, dir: &TempDir, episode_id: i64) {
    clear_seeded_episode_files(storage, episode_id).await;
    download_episode(
        storage,
        dir,
        episode_id,
        "s01e01.first.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    clean_episode_files(storage, episode_id, days_ago(DELETED_DAYS_AGO)).await;
    storage
        .episodes()
        .set_monitored(episode_id, true)
        .await
        .expect("operator re-monitors");
}

async fn land_season_pack(
    storage: &Storage,
    dir: &TempDir,
    episode_ids: &[i64],
    landed_at: i64,
) -> std::path::PathBuf {
    let path = dir.path().join("s01.pack.mkv");
    std::fs::write(&path, b"pack").expect("write pack");
    let path_text = path.to_string_lossy().into_owned();
    for &episode_id in episode_ids {
        record_episode_event(
            storage,
            episode_id,
            EpisodeHistoryKind::Grabbed,
            Some("s01.pack".to_owned()),
            landed_at - 3_600,
        )
        .await;
    }
    let files = storage.episode_files();
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            path_text.clone(),
            9,
            None,
            None,
            at(landed_at),
        ))
        .await
        .expect("pack file");
    files
        .attach(pack.id, episode_ids)
        .await
        .expect("attach pack");
    for &episode_id in episode_ids {
        record_episode_event(
            storage,
            episode_id,
            EpisodeHistoryKind::Imported,
            Some(path_text.clone()),
            landed_at,
        )
        .await;
    }
    path
}

async fn episode_redownloaded_after_cleanup(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
) -> std::path::PathBuf {
    episode_remonitored_after_cleanup(storage, dir, episode_id).await;
    download_episode(
        storage,
        dir,
        episode_id,
        "s01e01.again.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await
}

async fn land_movie_file(
    storage: &Storage,
    dir: &TempDir,
    movie_id: i64,
    name: &str,
    event: MovieHistoryKind,
    quality: QualityTier,
    landed_at: i64,
) -> std::path::PathBuf {
    let files = storage.movie_files();
    let path = dir.path().join(name);
    std::fs::write(&path, b"movie").expect("write movie file");
    let path_text = path.to_string_lossy().into_owned();
    let landed = NewMovieHistory {
        movie_id,
        event,
        detail: Some(path_text.clone()),
        created_at: at(landed_at),
    };
    let current = files.by_movie(movie_id).await.expect("current files");
    let replaced = match current.first() {
        Some(previous) if event == MovieHistoryKind::Upgraded => files
            .delete_recorded(previous.id, &previous.path, previous.grab_id, &landed, None)
            .await
            .expect("replace file"),
        _ => false,
    };
    files
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            path_text.clone(),
            5,
            quality,
            at(landed_at),
        ))
        .await
        .expect("movie file");
    if !replaced {
        storage
            .movie_history()
            .insert(&landed)
            .await
            .expect("movie history");
    }
    path
}

async fn download_movie(
    storage: &Storage,
    dir: &TempDir,
    movie_id: i64,
    name: &str,
    event: MovieHistoryKind,
    landed_at: i64,
) -> std::path::PathBuf {
    record_movie_event(
        storage,
        movie_id,
        MovieHistoryKind::Grabbed,
        Some(name.to_owned()),
        landed_at - 3_600,
    )
    .await;
    land_movie_file(
        storage,
        dir,
        movie_id,
        name,
        event,
        QualityTier::WebDl1080p,
        landed_at,
    )
    .await
}

async fn record_movie_event(
    storage: &Storage,
    movie_id: i64,
    event: MovieHistoryKind,
    detail: Option<String>,
    occurred_at: i64,
) {
    storage
        .movie_history()
        .insert(&NewMovieHistory {
            movie_id,
            event,
            detail,
            created_at: at(occurred_at),
        })
        .await
        .expect("movie history");
}

async fn delete_movie_files(storage: &Storage, movie_id: i64, deleted_at: i64) {
    let files = storage.movie_files();
    let deleted = NewMovieHistory {
        movie_id,
        event: MovieHistoryKind::Deleted,
        detail: None,
        created_at: at(deleted_at),
    };
    for file in files.by_movie(movie_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove movie file");
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &deleted, None)
            .await
            .expect("delete file row");
    }
}

async fn movie_readded_after_cleanup(storage: &Storage, dir: &TempDir) -> std::path::PathBuf {
    let movie_id = seed_movie_row(storage, dir, days_ago(READDED_DAYS_AGO)).await;
    download_movie(
        storage,
        dir,
        movie_id,
        "matrix.again.mkv",
        MovieHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await
}

// A grab of E01 by number whose release titles E02, its file recorded on
// E01 with the grab's and the import's history, as the import by number
// left it.
async fn record_misfiled_grab(storage: &Storage, dir: &TempDir, series_id: i64, e1: i64) {
    let release = "The.Show.2020.S01E01.Second.1080p.WEB-DL.x264-GRP";
    let grabbed_at = days_ago(FIRST_ACQUIRED_DAYS_AGO);
    let grab = storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            external_id: Some("hash-second".to_owned()),
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Series,
                id: series_id,
            }),
            status: cider_core::GrabStatus::Imported,
            ..test_util::new_grab("rid-second", release, grabbed_at)
        })
        .await
        .expect("grab");
    let numbered = dir
        .path()
        .join("The Show")
        .join("Season 01")
        .join("The Show - S01E01 - Pilot WEBDL-1080p.mkv");
    std::fs::create_dir_all(numbered.parent().expect("season folder")).expect("mkdir");
    std::fs::write(&numbered, b"the second episode").expect("write");
    let file = storage
        .episode_files()
        .create(&cider_storage::NewEpisodeFile {
            path: numbered.to_string_lossy().into_owned(),
            size_bytes: 18,
            quality: Some(QualityTier::WebDl1080p),
            parsed: None,
            imported_at: at(grabbed_at),
            grab_id: Some(grab.id),
        })
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[e1])
        .await
        .expect("attach");
    for (kind, release_title) in [
        (EpisodeHistoryKind::Grabbed, release.to_owned()),
        (EpisodeHistoryKind::Imported, file.path.clone()),
    ] {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id: e1,
                kind,
                release_title: Some(release_title),
                quality: Some(QualityTier::WebDl1080p),
                error: None,
                grab_id: (kind == EpisodeHistoryKind::Grabbed).then_some(grab.id),
                created_at: at(grabbed_at),
            })
            .await
            .expect("history");
    }
}

// The boot re-file moves the file recorded on E01 onto E02, which its
// release's title names; the quorum watched E02 before, so not that file.
#[tokio::test]
async fn a_watch_before_the_re_file_moved_a_file_onto_its_episode_does_not_delete_it() {
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    for (episode, title) in [(e1, "Pilot"), (e2, "Second")] {
        storage
            .episodes()
            .update(
                episode,
                &cider_storage::EpisodeUpdate {
                    title: Some(title.to_owned()),
                    aired_at: None,
                    monitored: None,
                },
            )
            .await
            .expect("title");
    }
    record_misfiled_grab(&storage, &dir, series_id, e1).await;
    let refiled = cider_import::tv::refile::run(
        &storage,
        &[],
        &cider_import::AdoptionLock::default(),
        at(days_ago(REWATCHED_DAYS_AGO)),
    )
    .await;
    assert_eq!(1, refiled.moved, "the file moves onto E02");
    let moved = storage
        .episode_files()
        .for_episode(e2)
        .await
        .expect("E02 files")
        .into_iter()
        .next()
        .expect("E02 holds the file");
    let server = MockServer::start().await;
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) }
        ]),
    )
    .await;
    mount_sibling_episode(&server).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        report.episodes.is_empty(),
        "a watch before the re-file is not a watch of the file it moved: {report:?}",
    );
    assert!(
        std::path::Path::new(&moved.path).exists(),
        "the moved file stays on disk"
    );
    storage.close().await;
}
