// The lines have to reach the production log, whose filter holds the rest of `cider_api` at WARN.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use axum::extract::{Path, State};
use cider_api::EventHub;
use cider_api::file_delete::{self, DeleteFileParams, DeletePurpose};
use cider_api::movie_routes::files::delete_movie_file;
use cider_api::music_routes::files::delete_album_file;
use cider_api::series_routes::files::delete_episode_file;
use cider_common::api::AppQuery;
use cider_common::log_capture::LogCapture;
use cider_core::{GrabStatus, GrabTargetKind, MediaType, QualityTier, TmdbId};
use cider_import::AdoptionLock;
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, GrabbedBy, NewEpisode, NewEpisodeFile, NewGrab, NewMovie, NewMovieFile,
    NewRootFolder, NewSeason, NewTrack, NewTrackFile, Storage, StorageError,
};

#[tokio::test]
async fn a_linked_file_logs_that_its_own_grab_resolved_the_release() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = movie(&storage).await;
    let grab_id = grab(&storage, movie_id, "rid-linked", GrabStatus::Imported).await;
    let file_id = file(&storage, movie_id, "/data/MARK_linked.mkv", Some(grab_id)).await;

    delete(&storage, movie_id, file_id).await;

    assert!(
        capture.has_line_with(&[
            "MARK_linked.mkv",
            "resolution=\"linked\"",
            &format!("grab_id={grab_id}"),
            "release_id=rid-linked",
        ]),
        "a linked file's delete logs the grab that landed it; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_file_that_names_no_grab_logs_that_its_release_is_unknown() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = movie(&storage).await;
    grab(&storage, movie_id, "rid-another", GrabStatus::Imported).await;
    let file_id = file(&storage, movie_id, "/data/MARK_unlinked.mkv", None).await;

    delete(&storage, movie_id, file_id).await;

    assert!(
        capture.has_line_with(&[
            "MARK_unlinked.mkv",
            "resolution=\"unresolved\"",
            "reason=NoGrabRecorded",
        ]),
        "a delete that blocklists nothing logs why; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_file_whose_grab_is_open_logs_why_nothing_resolved() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = movie(&storage).await;
    let grab_id = grab(&storage, movie_id, "rid-open", GrabStatus::Grabbed).await;
    let file_id = file(&storage, movie_id, "/data/MARK_open.mkv", Some(grab_id)).await;

    delete(&storage, movie_id, file_id).await;

    assert!(
        capture.has_line_with(&[
            "MARK_open.mkv",
            "resolution=\"unresolved\"",
            &format!("LinkedGrabOpen {{ grab_id: {grab_id} }}"),
        ]),
        "a delete that blocklists nothing logs why; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_movie_file_delete_logs_what_the_operator_asked() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = movie(&storage).await;
    let grab_id = grab(&storage, movie_id, "rid-movie-asked", GrabStatus::Imported).await;
    let file_id = file(
        &storage,
        movie_id,
        "/data/MARK_movie_asked.mkv",
        Some(grab_id),
    )
    .await;

    delete(&storage, movie_id, file_id).await;

    assert!(
        capture.has_line_with(&[
            " INFO cider_api::file_delete: operator deleted an imported file",
            "media=\"movie\"",
            &format!("target_id={movie_id}"),
            &format!("file_id={file_id}"),
            "MARK_movie_asked.mkv",
            "delete_from_disk=false",
            "blocklist_release=true",
            "get_another_copy=false",
        ]),
        "a movie file's delete logs what was asked of it; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn an_episode_file_delete_logs_what_was_asked_and_its_release() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let series = GrabTarget {
        kind: GrabTargetKind::Series,
        id: 1,
    };
    test_util::seed_title(&storage, series).await;
    let season_id = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season")
        .id;
    let episode_id = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("episode")
        .id;
    let grab_id = imported_grab(&storage, series, "rid-episode-asked").await;
    let path = "/data/MARK_episode_asked.mkv";
    let files = storage.episode_files();
    let file_id = files
        .create(&NewEpisodeFile {
            grab_id: Some(grab_id),
            ..test_util::episode_file(
                path.to_owned(),
                5,
                Some(QualityTier::WebDl1080p),
                None,
                at(3),
            )
        })
        .await
        .expect("episode file")
        .id;
    files.attach(file_id, &[episode_id]).await.expect("attach");

    let _outcome = delete_episode_file(
        State(None),
        State(storage.clone()),
        State(EventHub::new()),
        Path((series.id, episode_id, file_id)),
        opted_in(path),
    )
    .await
    .expect("delete");

    assert_logged_with_release(
        capture,
        "episode",
        episode_id,
        file_id,
        "MARK_episode_asked.mkv",
        grab_id,
        "rid-episode-asked",
    );
}

#[tokio::test]
async fn a_track_file_delete_logs_what_was_asked_and_its_release() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = GrabTarget {
        kind: GrabTargetKind::Album,
        id: 1,
    };
    test_util::seed_title(&storage, album).await;
    let track_id = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Track".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track")
        .id;
    let grab_id = imported_grab(&storage, album, "rid-track-asked").await;
    let path = "/data/MARK_track_asked.flac";
    let file_id = storage
        .track_files()
        .insert(&NewTrackFile {
            grab_id: Some(grab_id),
            ..test_util::track_file(
                track_id,
                path.to_owned(),
                5,
                Some(QualityTier::Flac),
                None,
                at(3),
            )
        })
        .await
        .expect("track file")
        .id;

    let _outcome = delete_album_file(
        State(None),
        State(storage.clone()),
        State(EventHub::new()),
        State(AdoptionLock::default()),
        Path((album.id, file_id)),
        opted_in(path),
    )
    .await
    .expect("delete");

    assert_logged_with_release(
        capture,
        "track",
        track_id,
        file_id,
        "MARK_track_asked.flac",
        grab_id,
        "rid-track-asked",
    );
}

#[test]
fn a_delete_whose_row_went_after_the_disk_removal_warns_that_nothing_was_recorded() {
    let capture = LogCapture::ciderd();

    let answer = file_delete::require_committed(
        Ok(false),
        7,
        "/data/MARK_row_gone.mkv",
        DeletePurpose::GetAnother,
    );

    assert!(answer.is_err(), "a row gone answers an error: {answer:?}");
    assert!(
        capture.has_line_with(&[
            " WARN cider_api::file_delete: a deleted file left the disk but its row was already \
             removed, replaced or re-linked; nothing was recorded",
            "file_id=7",
            "MARK_row_gone.mkv",
        ]),
        "log:\n{}",
        capture.text(),
    );
}

#[test]
fn a_delete_whose_write_failed_after_the_disk_removal_warns_that_a_retry_completes_it() {
    let capture = LogCapture::ciderd();

    let answer = file_delete::require_committed(
        Err(StorageError::AlreadyExists("a row".to_owned())),
        8,
        "/data/MARK_write_failed.mkv",
        DeletePurpose::Delete {
            from_disk: true,
            blocklist: false,
        },
    );

    assert!(
        answer.is_err(),
        "a failed write answers an error: {answer:?}"
    );
    assert!(
        capture.has_line_with(&[
            " WARN cider_api::file_delete: a deleted file left the disk but its database delete \
             failed; nothing was recorded, and retrying the delete completes it",
            "file_id=8",
            "MARK_write_failed.mkv",
        ]),
        "log:\n{}",
        capture.text(),
    );
}

fn assert_logged_with_release(
    capture: &LogCapture,
    media: &str,
    target_id: i64,
    file_id: i64,
    marker: &str,
    grab_id: i64,
    release_id: &str,
) {
    let media = format!("media=\"{media}\"");
    let file_id = format!("file_id={file_id}");
    assert!(
        capture.has_line_with(&[
            " INFO cider_api::file_delete: operator deleted an imported file",
            &media,
            &format!("target_id={target_id}"),
            &file_id,
            marker,
            "delete_from_disk=false",
            "blocklist_release=true",
            "get_another_copy=false",
        ]),
        "the delete logs what was asked of it; log:\n{}",
        capture.text(),
    );
    assert!(
        capture.has_line_with(&[
            " INFO cider_api::file_delete: blocklisted the deleted file's release at the \
             operator's request",
            &media,
            &file_id,
            marker,
            "resolution=\"linked\"",
            &format!("grab_id={grab_id}"),
            &format!("release_id={release_id}"),
        ]),
        "the delete logs the release it blocklisted; log:\n{}",
        capture.text(),
    );
}

fn opted_in(path: &str) -> AppQuery<DeleteFileParams> {
    AppQuery::new(DeleteFileParams {
        path: path.to_owned(),
        size_bytes: 5,
        delete_from_disk: false,
        blocklist_release: true,
        get_another_copy: false,
    })
}

async fn imported_grab(storage: &Storage, target: GrabTarget, release_id: &str) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: None,
            download_client: 1,
            external_id: Some(format!("hash-{release_id}")),
            target: None,
            media_target: Some(target),
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: 2,
        })
        .await
        .expect("grab")
        .id
}

async fn movie(storage: &Storage) -> i64 {
    let root_folder_id = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data".to_owned(),
            media_type: MediaType::Movies,
            created_at: at(1),
        })
        .await
        .expect("root folder")
        .id;
    let quality_profile_id = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|profile| profile.profile.media_type == MediaType::Movies)
        .expect("seeded movie quality profile")
        .id;
    storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
            imdb_id: None,
            title: "Fight Club".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id,
            quality_profile_id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: at(1),
        })
        .await
        .expect("movie")
        .id
}

async fn grab(storage: &Storage, movie_id: i64, release_id: &str, status: GrabStatus) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: release_id.to_owned(),
            title: format!("{release_id} title"),
            indexer: None,
            download_client: 1,
            external_id: Some(format!("hash-{release_id}")),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            by: GrabbedBy::Cider,
            status,
            grabbed_at: 2,
        })
        .await
        .expect("grab")
        .id
}

async fn file(storage: &Storage, movie_id: i64, path: &str, grab_id: Option<i64>) -> i64 {
    storage
        .movie_files()
        .insert(&NewMovieFile {
            grab_id,
            ..test_util::movie_file(movie_id, path.to_owned(), 5, QualityTier::WebDl1080p, at(3))
        })
        .await
        .expect("movie file")
        .id
}

async fn delete(storage: &Storage, movie_id: i64, file_id: i64) {
    let path = storage
        .movie_files()
        .by_id(file_id)
        .await
        .expect("file reads back")
        .expect("the file row exists")
        .path;
    let _outcome = delete_movie_file(
        State(None),
        State(storage.clone()),
        State(EventHub::new()),
        Path((movie_id, file_id)),
        opted_in(&path),
    )
    .await
    .expect("delete");
}
