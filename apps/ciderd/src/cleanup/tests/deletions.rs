use std::collections::BTreeMap;

use cider_api::CleanupReport;
use cider_core::{EpisodeHistoryKind, GrabTargetKind, MediaType, QualityTier};
use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    ActivityFilter, ActivityKind, ActivityKinds, ActivityMedia, GrabTarget, Storage,
};
use tempfile::TempDir;
use wiremock::{MockServer, ResponseTemplate};

use crate::acquire::test_support::TorrentUnderWay;
use crate::library_publisher::test::RecordingLibrary;

use super::{
    EPISODE_KEY, FRIEND, LONG_AGO, OWNER, SIBLING_EPISODE_KEY, days_ago, event_bus, mount_plex,
    mount_sibling_episode, plex_for, policy, run_once, seed_movie, seed_movie_with_file_at,
    seed_movie_with_file_in, seed_series, seed_series_with_file_at, seed_series_with_file_in,
    watched_by_quorum,
};

#[tokio::test]
async fn report_mode_plans_but_touches_nothing_and_records_a_run() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(1, report.movies.len(), "the report plans the movie");
    assert_eq!(1, report.episodes.len(), "the report plans the episode");
    assert_eq!(3, report.accounts.len(), "the report lists all accounts");
    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "report mode must not delete the movie",
    );
    assert!(movie_path.exists());
    assert!(episode_path.exists());
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(episode.monitored, "report mode must not unmonitor");
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    assert_eq!(1, runs.len(), "the run is recorded");
    assert_eq!("report", runs[0].mode);
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_no_file_of_an_episode_while_another_lies_outside_every_root() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, inside_path) = seed_series(&storage, &dir).await;
    let outside = TempDir::new().expect("outside dir");
    let outside_path = outside.path().join("s01e01.part2.mkv");
    std::fs::write(&outside_path, b"episode").expect("write outside episode file");
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            outside_path.to_string_lossy().into_owned(),
            7,
            Some(QualityTier::WebDl1080p),
            None,
            // Imported before the inside file, so the clean reaches it second.
            at(1),
        ))
        .await
        .expect("outside episode file");
    storage
        .episode_files()
        .attach(file.id, &[e1])
        .await
        .expect("attach");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let rows = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("episode files")
        .len();
    assert_eq!(
        (true, true, 2),
        (inside_path.exists(), outside_path.exists(), rows),
        "one episode file outside every tv root refuses the whole clean before any file goes",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_leaves_an_episode_whose_clean_is_refused_as_it_was() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    let (_series, e1, _e2, episode_path) = seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let monitored = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present")
        .monitored;
    let deleted_rows = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Deleted)
        .count();
    assert_eq!(
        (true, true, 0),
        (monitored, episode_path.exists(), deleted_rows),
        "a refused clean leaves the episode monitored, its file on disk and no deleted row",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_keeps_a_watched_file_outside_every_root_of_its_kind() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    let (movie_id, movie_path) = seed_movie_with_file_in(&storage, &dir, &outside).await;
    let inside_path = dir.path().join("matrix.part2.mkv");
    std::fs::write(&inside_path, b"movie").expect("write inside movie file");
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            inside_path.to_string_lossy().into_owned(),
            5,
            QualityTier::WebDl1080p,
            at(2),
        ))
        .await
        .expect("inside movie file");
    let (_series, e1, _e2, episode_path) = seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let movie_kept = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("by_id")
        .is_some();
    let episode_files = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("episode files")
        .len();
    assert_eq!(
        (true, true, true, 1, true, 0, 0),
        (
            movie_kept,
            movie_path.exists(),
            inside_path.exists(),
            episode_files,
            episode_path.exists(),
            report.movies.len(),
            report.episodes.len(),
        ),
        "a watched movie or episode file outside every root of its kind is refused: \
             no file of the movie goes, the files and their rows stay, and the run reports \
             nothing cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_lists_of_the_movie_it_deletes() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, _movie_path) = seed_movie(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Movies,
            LibraryChangeAction::Removed,
            movie_id
        )],
        library.told(),
        "the deleted movie is reported removed",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_pages_once_of_the_series_it_took_files_from() {
    let TestStorage { storage, dir } = storage().await;
    let (series, ..) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Tv,
            LibraryChangeAction::Changed,
            series
        )],
        library.told(),
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_lists_nothing_of_a_refused_delete() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    seed_movie_with_file_in(&storage, &dir, &outside).await;
    seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        Vec::<LibraryChange>::new(),
        library.told(),
        "a movie or an episode whose delete is refused stays and is reported nowhere",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_deletes_movie_and_cleans_episode() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        None,
        storage.movies().by_id(movie_id).await.expect("by_id"),
        "the watched movie row is deleted",
    );
    assert!(!movie_path.exists(), "the watched movie file is removed");
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("the episode row stays");
    assert!(!episode.monitored, "the watched episode is unmonitored");
    assert!(!episode_path.exists(), "the episode file is removed");
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    assert_eq!(
        vec![Some("removed after watching")],
        trail
            .iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Deleted)
            .map(|row| row.release_title.as_deref())
            .collect::<Vec<_>>(),
        "the deletion is recorded in episode history as a removal after watching",
    );
    let sibling = storage
        .episodes()
        .by_id(e2)
        .await
        .expect("sibling")
        .expect("present");
    assert!(sibling.monitored, "the unwatched sibling stays monitored");
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_the_movie_folder_a_watched_movie_leaves_empty() {
    let TestStorage { storage, dir } = storage().await;
    let folder = dir.path().join("The Matrix (1999)");
    let (_movie_id, movie_path) =
        seed_movie_with_file_at(&storage, &dir, folder.join("matrix.mkv")).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        (false, false, true),
        (movie_path.exists(), folder.exists(), dir.path().is_dir()),
        "the watched movie's file and the folder it emptied go; the movies root stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_the_season_and_series_folders_a_cleaned_episode_leaves_empty() {
    let TestStorage { storage, dir } = storage().await;
    let series_folder = dir.path().join("The Show");
    let (_series, _e1, _e2, episode_path) = seed_series_with_file_at(
        &storage,
        &dir,
        series_folder.join("Season 01").join("s01e01.mkv"),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        (false, false, true),
        (
            episode_path.exists(),
            series_folder.exists(),
            dir.path().is_dir()
        ),
        "the cleaned episode's file and the season and series folders it emptied go; the \
             tv root stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_cleaned_movie_takes_the_copy_it_was_downloading_from_the_client() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, _path) = seed_movie(&storage, &dir).await;
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: movie_id,
    };
    let torrent = TorrentUnderWay::grabbed_for(&storage, movie, ResponseTemplate::new(200)).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(1, report.movies.len(), "the watched movie is cleaned");
    torrent.is_removed_with_its_files().await;
    storage.close().await;
}

#[tokio::test]
async fn an_execute_run_reports_only_the_movies_it_removed() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    std::fs::remove_file(&movie_path).expect("drop the movie file");
    std::fs::create_dir(&movie_path).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "a movie whose files would not delete stays in the library",
    );
    assert!(
        report.movies.is_empty(),
        "the report lists only removed movies, got {:?}",
        report.movies,
    );
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    let persisted: CleanupReport =
        serde_json::from_str(&runs[0].report).expect("the persisted report parses");
    assert!(persisted.movies.is_empty(), "the persisted report agrees");
    storage.close().await;
}

#[tokio::test]
async fn an_execute_run_reports_only_the_episodes_it_cleaned() {
    let TestStorage { storage, dir } = storage().await;
    seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    std::fs::remove_file(&episode_path).expect("drop the episode file");
    std::fs::create_dir(&episode_path).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .len(),
        "an episode whose file would not delete keeps its file row",
    );
    assert!(
        report.episodes.is_empty(),
        "the report lists only cleaned episodes, got {:?}",
        report.episodes,
    );
    assert_eq!(1, report.movies.len(), "the removed movie is still listed");
    assert_eq!(1, report.skipped, "the failed episode counts as skipped");
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    let persisted: CleanupReport =
        serde_json::from_str(&runs[0].report).expect("the persisted report parses");
    assert!(persisted.episodes.is_empty(), "the persisted report agrees");
    assert_eq!(
        1, persisted.skipped,
        "the persisted report counts the failed episode"
    );
    storage.close().await;
}

async fn share_a_file_watched_by_quorum(
    storage: &Storage,
    dir: &TempDir,
    server: &MockServer,
    episodes: [i64; 2],
    imported_at: i64,
) -> std::path::PathBuf {
    let pack_path = dir.path().join("s01e01-e02.mkv");
    std::fs::write(&pack_path, b"pack").expect("write pack");
    let files = storage.episode_files();
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            pack_path.to_string_lossy().into_owned(),
            9,
            None,
            None,
            at(imported_at),
        ))
        .await
        .expect("pack file");
    files.attach(pack.id, &episodes).await.expect("attach");
    mount_plex(
        server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
        ]),
    )
    .await;
    mount_sibling_episode(server).await;
    pack_path
}

async fn assert_shared_file_kept_for(storage: &Storage, episodes: [i64; 2]) {
    for episode_id in episodes {
        assert!(
            !storage
                .episode_files()
                .for_episode(episode_id)
                .await
                .expect("files")
                .is_empty(),
            "episode {episode_id} keeps its file row",
        );
        assert!(
            !storage
                .episode_history()
                .by_episode(episode_id)
                .await
                .expect("history")
                .iter()
                .any(|row| row.kind == EpisodeHistoryKind::Deleted),
            "episode {episode_id} records no deletion",
        );
    }
}

#[tokio::test]
async fn a_sibling_is_not_reported_cleaned_when_their_shared_file_fails_to_delete() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, single) = seed_series(&storage, &dir).await;
    let files = storage.episode_files();
    for file in files.for_episode(e1).await.expect("files") {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear single file");
    }
    std::fs::remove_file(&single).expect("drop the single file");
    let server = MockServer::start().await;
    let pack_path = share_a_file_watched_by_quorum(&storage, &dir, &server, [e1, e2], 3).await;
    std::fs::remove_file(&pack_path).expect("drop the pack");
    std::fs::create_dir(&pack_path).expect("a directory the file delete cannot remove");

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
        "neither episode sharing the undeleted file is reported cleaned, got {:?}",
        report.episodes,
    );
    assert_eq!(2, report.skipped, "both episodes count as skipped");
    assert_shared_file_kept_for(&storage, [e1, e2]).await;
    storage.close().await;
}

#[tokio::test]
async fn a_failed_episode_keeps_the_file_it_shares_for_the_next_run() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, single) = seed_series(&storage, &dir).await;
    std::fs::remove_file(&single).expect("drop the single file");
    std::fs::create_dir(&single).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    // Imported before the single file, so E01 tries the single file first.
    let pack_path = share_a_file_watched_by_quorum(&storage, &dir, &server, [e1, e2], 1).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        pack_path.exists(),
        "the file shared with the failed E01 stays on disk",
    );
    assert!(
        report.episodes.is_empty(),
        "E02 is kept with the file it shares with E01, got {:?}",
        report.episodes,
    );
    assert_eq!(2, report.skipped, "both episodes count as skipped");
    assert_shared_file_kept_for(&storage, [e1, e2]).await;
    storage.close().await;
}

#[tokio::test]
async fn cleanup_movie_and_episode_deletes_reach_the_activity_timeline() {
    let TestStorage { storage, dir } = storage().await;
    seed_movie(&storage, &dir).await;
    let (series_id, e1, _e2, _episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let deletes = storage
        .activity()
        .page(
            ActivityFilter {
                media: None,
                kinds: ActivityKinds::new(vec![ActivityKind::Deleted]),
            },
            None,
            50,
        )
        .await
        .expect("timeline")
        .items;
    let mut entries = deletes
        .iter()
        .map(|row| (row.media, row.title_id, row.episode_id, row.title.as_str()))
        .collect::<Vec<_>>();
    entries.sort_unstable_by_key(|entry| entry.2);
    assert_eq!(
        vec![
            (Some(ActivityMedia::Movie), None, None, "The Matrix"),
            (
                Some(ActivityMedia::Series),
                Some(series_id),
                Some(e1),
                "The Show"
            ),
        ],
        entries,
        "the movie delete shows from the run report, the episode delete from its history",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failed_episode_history_write_leaves_the_file_row_for_the_next_run() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();
    cider_test_support::fail_inserts(&storage, "episode_history").await;

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !episode_path.exists(),
        "the file leaves the disk before the database writes run",
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .len(),
        "the row delete rolls back with the failed history write, so the next run sees the file",
    );
    cider_test_support::clear_insert_fault(&storage, "episode_history").await;

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .is_empty(),
        "the next run removes the row",
    );
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    // Deliberately partial: history rows are compared by `kind` only; their
    // `id`, `episode_id`, `release_title`, `quality`, `error` and
    // `created_at` are not what the next run proves.
    assert_eq!(
        vec![EpisodeHistoryKind::Deleted],
        trail.iter().map(|row| row.kind).collect::<Vec<_>>(),
        "and records the delete exactly once",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_file_row_gone_before_its_clean_records_nothing() {
    use super::super::{EpisodePlan, PlannedEpisodeFile, clean_episode};
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let file = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("files")
        .into_iter()
        .next()
        .expect("the seeded episode has a file");
    let file_id = file.id;
    let plan = EpisodePlan {
        episode_id: e1,
        series_id,
        series_title: "The Show".to_owned(),
        season: 1,
        number: 1,
        monitored: true,
        files: vec![PlannedEpisodeFile {
            file_id,
            path: file.path,
            bytes: file.size_bytes,
            quality: file.quality,
            grab_id: file.grab_id,
            backed_episodes: vec![e1],
            deletable: true,
        }],
    };
    // The out-of-band sweep retires the row after the plan has read it.
    assert!(
        storage
            .episode_files()
            .delete_vanished(file_id, &plan.files[0].path, at(days_ago(0)))
            .await
            .expect("the sweep retires the row"),
        "precondition: the sweep's retirement matched",
    );

    clean_episode(&storage, &plan, &mut BTreeMap::new())
        .await
        .expect("a row already gone does not fail the clean");

    assert!(!episode_path.exists(), "the file still leaves the disk");
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    // Deliberately partial: the sweep's row is identified by `kind` and the
    // note it carries; its `id`, `episode_id`, `quality`, `error` and
    // `created_at` are not what the clean proves.
    assert_eq!(
        vec![(
            EpisodeHistoryKind::Deleted,
            Some(format!(
                "file disappeared outside cider: {}",
                plan.files[0].path
            )),
        )],
        trail
            .into_iter()
            .map(|row| (row.kind, row.release_title))
            .collect::<Vec<_>>(),
        "a row already gone records no delete beyond the sweep's",
    );
    storage.close().await;
}

#[tokio::test]
async fn shared_season_pack_file_is_kept_when_a_sibling_is_unwatched() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, _single) = seed_series(&storage, &dir).await;
    // Replace the single-episode file with a pack backing BOTH episodes.
    let pack_path = dir.path().join("s01e01-e02.mkv");
    std::fs::write(&pack_path, b"pack").expect("write pack");
    let files = storage.episode_files();
    let existing = files.for_episode(e1).await.expect("files");
    for file in existing {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear single file");
    }
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            pack_path.to_string_lossy().into_owned(),
            9,
            None,
            None,
            at(3),
        ))
        .await
        .expect("pack file");
    files.attach(pack.id, &[e1, e2]).await.expect("attach");

    let server = MockServer::start().await;
    // Only E01 is watched by quorum; E02 (backed by the same file) is not.
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
        ]),
    )
    .await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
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
        !episode.monitored,
        "the watched episode is still unmonitored"
    );
    assert!(
        pack_path.exists(),
        "a file shared with an unwatched sibling must stay on disk",
    );
    assert!(
        !storage
            .episode_files()
            .for_episode(e2)
            .await
            .expect("files")
            .is_empty(),
        "the sibling keeps its file row",
    );
    storage.close().await;
}
