#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    EpisodeCopyChange, EpisodeRefile, EpisodeRelocation, EpisodeUnlink, HeldEpisodeFile,
    NewEpisodeFile, NewEpisodeImport, OnDelete, SettledEpisodeCopy, StorageError,
};
use crate::repo::activity_event::CopySettled;
use crate::repo::blocklist::NewBlocklistEntry;
use crate::repo::episode::NewEpisode;
use crate::repo::episode_history::NewEpisodeHistory;
use crate::repo::grab_history::{GrabbedBy, NewGrab};
use crate::repo::quality_profile::NewQualityProfile;
use crate::repo::rejection::Rejection;
use crate::repo::root_folder::NewRootFolder;
use crate::repo::season::NewSeason;
use crate::repo::series::NewSeries;
use crate::storage::Storage;
use crate::test_util::{self, TestStorage, at, storage};
use cider_core::{
    EpisodeFile, EpisodeHistoryKind, GrabStatus, MediaType, ProfileLanguage, QualityProfile,
    QualityTier, SeriesStatus, TvdbId,
};
use jiff::Timestamp;
use std::collections::BTreeSet;

// `id` is insert-assigned; `release_title` and `error` stay empty on a delete row.
#[derive(Debug, PartialEq, Eq)]
struct RecordedRow {
    kind: EpisodeHistoryKind,
    quality: Option<QualityTier>,
    created_at: Timestamp,
}

#[tokio::test]
async fn create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episode_files();
    let created = repo
        .create(&sample("/data/tv/s01e01.mkv"))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(8_000_000_000, loaded.size_bytes);
    assert_eq!(Some(QualityTier::WebDl1080p), loaded.quality);
    assert_eq!(Some(r#"{"release":"x"}"#.to_owned()), loaded.parsed);
}

#[tokio::test]
async fn a_stored_quality_naming_no_tier_fails_the_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episode_files();
    let created = repo
        .create(&sample("/data/tv/s01e01.mkv"))
        .await
        .expect("create");
    sqlx::query("UPDATE episode_files SET quality = 'WebDL1080' WHERE id = ?1")
        .bind(created.id)
        .execute(storage.pool().write())
        .await
        .expect("raw write");

    let read = repo.by_id(created.id).await;

    assert!(
        matches!(read, Err(StorageError::MalformedData(_))),
        "an unknown stored quality is a decode error, got {read:?}",
    );
}

#[tokio::test]
async fn a_stored_grab_link_reads_back_through_every_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (episode_id, _other) = two_episodes(&storage).await;
    let grab_id = landed_grab(&storage).await;
    let repo = storage.episode_files();
    let created = repo
        .create(&NewEpisodeFile {
            grab_id: Some(grab_id),
            ..sample("/data/tv/linked.mkv")
        })
        .await
        .expect("create");
    repo.attach(created.id, &[episode_id])
        .await
        .expect("attach");
    let stored: (Option<i64>, i64) =
        sqlx::query_as("SELECT grab_id, imported_at FROM episode_files WHERE id = ?1")
            .bind(created.id)
            .fetch_one(storage.pool().read())
            .await
            .expect("raw read");

    let reads = vec![
        repo.by_id(created.id).await.expect("by_id"),
        repo.by_path(&created.path).await.expect("by_path"),
        repo.for_episode(episode_id)
            .await
            .expect("for_episode")
            .pop(),
    ];
    assert_eq!(
        (
            (Some(grab_id), 1_000),
            Some(grab_id),
            vec![Some(created.clone()); 3]
        ),
        (stored, created.grab_id, reads),
        "the create stores the grab link beside its landing time, returns it, and \
             every read decodes it",
    );
}

#[tokio::test]
async fn by_path_finds_the_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episode_files();
    let created = repo.create(&sample("/x.mkv")).await.expect("create");
    let loaded = repo
        .by_path("/x.mkv")
        .await
        .expect("by_path")
        .expect("some");
    assert_eq!(created.id, loaded.id);
    assert_eq!(None, repo.by_path("/nope.mkv").await.expect("absent"));
}

#[tokio::test]
async fn a_settled_copy_replaces_a_file_and_keeps_its_events_on_each_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (first, second) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let replaced = repo
        .create(&sample("/data/tv/Show/Season 01/s01e01e02.mkv"))
        .await
        .expect("create");
    repo.attach(replaced.id, &[first, second])
        .await
        .expect("attach");
    let both = [first, second];
    let landed = NewEpisodeImport {
        file: sample("/data/tv/Show/Season 01/Show - S01E01-E02 Bluray-1080p.mkv"),
        episode_ids: &both,
        upgraded_episode_ids: &BTreeSet::from(both),
        superseded: &[],
        unlinked: &[],
        monitors_landed: false,
        settled: &[],
    };
    let settled = [CopySettled::Replaced {
        replaced: replaced.path.clone(),
        kept: landed.file.path.clone(),
    }];

    let written = repo
        .record_settled(&SettledEpisodeCopy {
            change: EpisodeCopyChange::Replaced {
                landed: &landed,
                replaced: &replaced,
            },
            episode_ids: &both,
            settled: &settled,
            at: at(300),
        })
        .await
        .expect("record");

    let paths = |files: Vec<EpisodeFile>| -> Vec<String> {
        files.into_iter().map(|file| file.path).collect()
    };
    assert_eq!(
        (
            true,
            vec![landed.file.path.clone()],
            vec![landed.file.path.clone()],
            vec![EpisodeHistoryKind::Upgraded],
            vec!["replaced".to_owned()],
            vec!["replaced".to_owned()],
        ),
        (
            written,
            paths(repo.for_episode(first).await.expect("first")),
            paths(repo.for_episode(second).await.expect("second")),
            recorded(&storage, first)
                .await
                .into_iter()
                .map(|row| row.kind)
                .collect::<Vec<_>>(),
            copy_settled_reasons(&storage, first).await,
            copy_settled_reasons(&storage, second).await,
        ),
        "the better copy backs both episodes with an upgrade, and the replace is kept \
             as an event of each",
    );
}

#[tokio::test]
async fn a_settled_copy_whose_replaced_row_changed_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (first, _second) = two_episodes(&storage).await;
    let grab_id = landed_grab(&storage).await;
    let repo = storage.episode_files();
    let held = repo
        .create(&sample("/data/tv/Show/Season 01/s01e01.mkv"))
        .await
        .expect("create");
    repo.attach(held.id, &[first]).await.expect("attach");
    let relinked = EpisodeFile {
        grab_id: Some(grab_id),
        ..held.clone()
    };
    let only = [first];
    let landed = NewEpisodeImport {
        file: sample("/data/tv/Show/Season 01/Show - S01E01 Bluray-1080p.mkv"),
        episode_ids: &only,
        upgraded_episode_ids: &BTreeSet::from(only),
        superseded: &[],
        unlinked: &[],
        monitors_landed: false,
        settled: &[],
    };

    let recorded = repo
        .record_settled(&SettledEpisodeCopy {
            change: EpisodeCopyChange::Replaced {
                landed: &landed,
                replaced: &relinked,
            },
            episode_ids: &only,
            settled: &[CopySettled::Replaced {
                replaced: held.path.clone(),
                kept: landed.file.path.clone(),
            }],
            at: at(300),
        })
        .await
        .expect("record");

    assert_eq!(
        (false, vec![held], Vec::<String>::new()),
        (
            recorded,
            repo.for_episode(first).await.expect("files"),
            copy_settled_reasons(&storage, first).await,
        ),
        "a replaced row whose grab link changed refuses the whole copy",
    );
}

async fn copy_settled_reasons(storage: &Storage, episode_id: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT reason FROM activity_event
              WHERE kind = 'copy_settled' AND subject_kind = 'episode' AND subject_id = ?1
              ORDER BY id",
    )
    .bind(episode_id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the events read")
}

#[tokio::test]
async fn a_settled_move_changes_the_row_it_was_read_as_and_keeps_its_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (episode_id, _other) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo
        .create(&sample("/data/tv/copy/s01e01.mkv"))
        .await
        .expect("create");
    repo.attach(file.id, &[episode_id]).await.expect("attach");
    let to = "/data/tv/Show/Season 01/Show - S01E01 Bluray-1080p.mkv";

    let moved = record_move(
        &storage,
        EpisodeRelocation {
            file: file.clone(),
            path: to.to_owned(),
            size_bytes: 9,
            quality: Some(QualityTier::BluRay1080p),
        },
    )
    .await;

    assert_eq!(
        (
            true,
            vec![EpisodeFile {
                path: to.to_owned(),
                size_bytes: 9,
                quality: Some(QualityTier::BluRay1080p),
                ..file.clone()
            }]
        ),
        (
            moved,
            repo.for_episode(episode_id).await.expect("for_episode")
        ),
        "the row keeps its id and its episode link at its new path",
    );
}

#[tokio::test]
async fn a_refile_of_a_row_whose_path_changed_since_it_was_read_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (from, to) = two_episodes(&storage).await;
    let grab_id = landed_grab(&storage).await;
    let repo = storage.episode_files();
    let read = repo
        .create(&NewEpisodeFile {
            grab_id: Some(grab_id),
            ..sample("/data/tv/Show/Season 01/Show - S01E01.mkv")
        })
        .await
        .expect("create");
    repo.attach(read.id, &[from]).await.expect("attach");
    let elsewhere = "/data/tv/Show/Season 01/moved by hand.mkv";
    let moved = record_move(
        &storage,
        EpisodeRelocation {
            file: read.clone(),
            path: elsewhere.to_owned(),
            size_bytes: read.size_bytes,
            quality: read.quality,
        },
    )
    .await;
    assert!(moved, "the row moves after the re-file read it");

    let refiled = repo
        .refile(
            &[EpisodeRefile {
                file: read.clone(),
                from_episode_id: from,
                to_episode_id: to,
                path: "/data/tv/Show/Season 01/Show - S01E02.mkv".to_owned(),
                release_title: "Breaking.Bad.S01E01.1080p.WEB-DL".to_owned(),
                grabbed_at: at(50),
            }],
            at(300),
        )
        .await
        .expect("refile");

    assert_eq!(
        (
            false,
            vec![EpisodeFile {
                path: elsewhere.to_owned(),
                ..read.clone()
            }],
            Vec::<EpisodeFile>::new(),
            Vec::<RecordedRow>::new(),
            Vec::<String>::new(),
        ),
        (
            refiled,
            repo.for_episode(from).await.expect("from"),
            repo.for_episode(to).await.expect("to"),
            recorded(&storage, to).await,
            copy_settled_reasons(&storage, to).await,
        ),
        "a row that moved since it was read keeps its path and episode, and the target \
             episode gets no file, history or event",
    );
}

#[tokio::test]
async fn a_settled_move_changes_nothing_when_the_id_was_reused_or_relinked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let grab_id = landed_grab(&storage).await;
    let repo = storage.episode_files();
    let read = repo
        .create(&sample("/data/tv/a.mkv"))
        .await
        .expect("create");
    sqlx::query("DELETE FROM episode_files WHERE id = ?1")
        .bind(read.id)
        .execute(storage.pool().write())
        .await
        .expect("the read row goes");
    let reused = repo
        .create(&sample("/data/tv/b.mkv"))
        .await
        .expect("create");
    let relinked = EpisodeFile {
        grab_id: Some(grab_id),
        ..reused.clone()
    };

    let mut moved = Vec::new();
    for stale in [&read, &relinked] {
        let relocation = EpisodeRelocation {
            file: stale.clone(),
            path: "/data/tv/c.mkv".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        moved.push(record_move(&storage, relocation).await);
    }

    assert_eq!(
        (read.id, vec![false, false], Some(reused.clone())),
        (
            reused.id,
            moved,
            repo.by_id(reused.id).await.expect("by_id")
        ),
        "a row whose id now names another file, or whose grab link changed, stays",
    );
}

#[tokio::test]
async fn duplicate_path_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episode_files();
    repo.create(&sample("/dup.mkv")).await.expect("first");
    let err = repo.create(&sample("/dup.mkv")).await;
    assert!(err.is_err(), "UNIQUE path must reject a duplicate");
}

#[tokio::test]
async fn one_file_attaches_to_two_episodes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo
        .create(&sample("/data/tv/s01e01-e02.mkv"))
        .await
        .expect("create");
    repo.attach(file.id, &[e1, e2]).await.expect("attach");

    // Both episode queries return the same file.
    let for_e1 = repo.for_episode(e1).await.expect("for e1");
    let for_e2 = repo.for_episode(e2).await.expect("for e2");
    assert_eq!(1, for_e1.len());
    assert_eq!(1, for_e2.len());
    assert_eq!(file.id, for_e1[0].id);
    assert_eq!(file.id, for_e2[0].id);
    assert_eq!(for_e1[0], for_e2[0], "the same file backs both episodes");
}

#[tokio::test]
async fn episode_ids_lists_every_attachment_in_order() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo.create(&sample("/multi.mkv")).await.expect("create");
    repo.attach(file.id, &[e2, e1]).await.expect("attach");
    // Returned ascending regardless of attach order.
    let mut expected = vec![e1, e2];
    expected.sort_unstable();
    assert_eq!(expected, repo.episode_ids(file.id).await.expect("ids"));
}

#[tokio::test]
async fn episode_ids_empty_for_unattached_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.episode_files();
    let file = repo.create(&sample("/orphan.mkv")).await.expect("create");
    assert!(repo.episode_ids(file.id).await.expect("ids").is_empty());
}

#[tokio::test]
async fn attach_empty_slice_is_a_noop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo.create(&sample("/x.mkv")).await.expect("create");
    repo.attach(file.id, &[]).await.expect("attach empty");
    assert!(repo.for_episode(e1).await.expect("for e1").is_empty());
}

#[tokio::test]
async fn attach_is_atomic_unknown_episode_rolls_back() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo.create(&sample("/x.mkv")).await.expect("create");
    // The second id is unknown: the whole batch must roll back, leaving e1
    // with no link.
    let err = repo.attach(file.id, &[e1, 9_999]).await;
    assert!(err.is_err(), "an unknown episode_id must fail the batch");
    assert!(
        repo.for_episode(e1).await.expect("for e1").is_empty(),
        "the first link must have rolled back with the batch",
    );
}

#[tokio::test]
async fn attach_duplicate_pair_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let file = repo.create(&sample("/x.mkv")).await.expect("create");
    repo.attach(file.id, &[e1]).await.expect("first attach");
    let err = repo.attach(file.id, &[e1]).await;
    assert!(
        matches!(err, Err(StorageError::AlreadyExists(_))),
        "a duplicate (file, episode) pair must be AlreadyExists, got {err:?}",
    );
}

#[tokio::test]
async fn delete_recorded_removes_the_row_and_its_links_and_records_every_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/pack.mkv")).await.expect("create");
    files.attach(file.id, &[e1, e2]).await.expect("attach");

    let matched = files
        .delete_recorded(
            file.id,
            &file.path,
            file.grab_id,
            &[deleted(e1), deleted(e2)],
            None,
        )
        .await
        .expect("delete_recorded");

    assert!(matched, "the row the caller resolved matches");
    assert_eq!(
        None,
        files.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert!(
        files.episode_ids(file.id).await.expect("links").is_empty(),
        "the links cascade with the row",
    );
    for episode in [e1, e2] {
        assert_eq!(
            vec![RecordedRow {
                kind: EpisodeHistoryKind::Deleted,
                quality: Some(QualityTier::WebDl1080p),
                created_at: at(2_000),
            }],
            recorded(&storage, episode).await,
            "episode {episode} records the delete",
        );
    }
}

#[tokio::test]
async fn delete_recorded_writes_nothing_when_the_rows_grab_link_changed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let (resolved, relinked) = (landed_grab(&storage).await, landed_grab(&storage).await);
    let files = storage.episode_files();
    let file = files
        .create(&NewEpisodeFile {
            grab_id: Some(resolved),
            ..sample("/e1.mkv")
        })
        .await
        .expect("create");
    files.attach(file.id, &[e1]).await.expect("attach");
    // Since the caller resolved the release from it, the row came to name
    // another grab.
    sqlx::query("UPDATE episode_files SET grab_id = ?1 WHERE id = ?2")
        .bind(relinked)
        .bind(file.id)
        .execute(storage.pool().write())
        .await
        .expect("re-link");

    let matched = files
        .delete_recorded(file.id, &file.path, Some(resolved), &[deleted(e1)], None)
        .await
        .expect("delete_recorded");

    assert_eq!(
        (
            false,
            Some(Some(relinked)),
            vec![e1],
            Vec::<RecordedRow>::new()
        ),
        (
            matched,
            files
                .by_id(file.id)
                .await
                .expect("by_id")
                .map(|row| row.grab_id),
            files.episode_ids(file.id).await.expect("links"),
            recorded(&storage, e1).await,
        ),
        "a row whose grab link changed matches nothing: it and its link stay, and \
             no history row is written",
    );
}

#[tokio::test]
async fn delete_recorded_rolls_back_whole_when_a_history_row_fails() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/pack.mkv")).await.expect("create");
    files.attach(file.id, &[e1, e2]).await.expect("attach");

    // The second row names an unknown episode, so it fails only after the
    // row delete and the first history row have run.
    let err = files
        .delete_recorded(
            file.id,
            &file.path,
            file.grab_id,
            &[deleted(e1), deleted(9_999)],
            None,
        )
        .await;

    assert!(err.is_err(), "a failing history row fails the whole delete");
    assert_eq!(
        Some(file.clone()),
        files.by_id(file.id).await.expect("by_id"),
        "the row is back",
    );
    assert_eq!(
        vec![e1, e2],
        files.episode_ids(file.id).await.expect("links"),
        "and so are its links",
    );
    assert!(
        recorded(&storage, e1).await.is_empty(),
        "the history row written before the failure rolled back too",
    );
}

#[tokio::test]
async fn asking_for_another_copy_monitors_every_episode_the_file_backed_and_no_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let e3 = unmonitored_season(&storage, &[e1, e2]).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/double.mkv")).await.expect("create");
    files.attach(file.id, &[e1, e2]).await.expect("attach");

    let matched = files
        .delete_recorded(
            file.id,
            &file.path,
            file.grab_id,
            &[deleted(e1), deleted(e2)],
            Some(OnDelete::GetAnother(None)),
        )
        .await
        .expect("delete_recorded");

    assert_eq!(
        (true, vec![true, true, false], false),
        (
            matched,
            monitored_episodes(&storage, &[e1, e2, e3]).await,
            season_monitored(&storage, e1).await,
        ),
        "both episodes of the double file are wanted again, their season and its other \
             episode stay as they were",
    );
}

#[tokio::test]
async fn a_delete_that_asks_for_no_other_copy_monitors_no_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    unmonitored_season(&storage, &[e1, e2]).await;
    let files = storage.episode_files();
    let rejection = Rejection::Release(NewBlocklistEntry {
        release_id: "rid-x".to_owned(),
        title: None,
        target: None,
        reason: "deleted by operator".to_owned(),
        indexer: None,
        blocklisted_at: 2_000,
    });
    for (episode, asked) in [(e1, None), (e2, Some(OnDelete::Reject(&rejection)))] {
        let file = files
            .create(&sample(&format!("/{episode}.mkv")))
            .await
            .expect("create");
        files.attach(file.id, &[episode]).await.expect("attach");
        files
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &[deleted(episode)],
                asked,
            )
            .await
            .expect("delete_recorded");
    }

    assert_eq!(
        vec![false, false],
        monitored_episodes(&storage, &[e1, e2]).await
    );
}

#[tokio::test]
async fn asking_for_another_copy_writes_nothing_when_the_row_changed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    unmonitored_season(&storage, &[e1, e2]).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/x.mkv")).await.expect("create");
    files.attach(file.id, &[e1]).await.expect("attach");

    let mut matched = Vec::new();
    for (path, grab_id) in [("/before.mkv", None), ("/x.mkv", Some(77))] {
        matched.push(
            files
                .delete_recorded(
                    file.id,
                    path,
                    grab_id,
                    &[deleted(e1)],
                    Some(OnDelete::GetAnother(None)),
                )
                .await
                .expect("delete_recorded"),
        );
    }

    assert_eq!(
        (
            vec![false, false],
            Some(file.clone()),
            vec![false],
            Vec::<RecordedRow>::new(),
        ),
        (
            matched,
            files.by_id(file.id).await.expect("by_id"),
            monitored_episodes(&storage, &[e1]).await,
            recorded(&storage, e1).await,
        ),
        "a replaced or re-linked row stays, and its episode is not monitored",
    );
}

#[tokio::test]
async fn delete_recorded_writes_nothing_when_the_path_no_longer_matches() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/x.mkv")).await.expect("create");
    files.attach(file.id, &[e1]).await.expect("attach");

    // Since it was read, the id came to name another file.
    let matched = files
        .delete_recorded(file.id, "/replaced.mkv", file.grab_id, &[deleted(e1)], None)
        .await
        .expect("delete_recorded");

    assert!(!matched, "a replaced row matches nothing");
    assert_eq!(
        Some(file.clone()),
        files.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert_eq!(
        vec![e1],
        files.episode_ids(file.id).await.expect("links"),
        "and so do its links",
    );
    assert!(
        recorded(&storage, e1).await.is_empty(),
        "no stale delete is recorded",
    );
}

#[tokio::test]
async fn delete_vanished_removes_the_row_and_records_the_disappearance_on_every_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/pack.mkv")).await.expect("create");
    files.attach(file.id, &[e1, e2]).await.expect("attach");

    let matched = files
        .delete_vanished(file.id, &file.path, at(2_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        None,
        files.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert!(
        files.episode_ids(file.id).await.expect("links").is_empty(),
        "the links cascade with the row",
    );
    for episode in [e1, e2] {
        assert_eq!(
            vec![vanished(episode, "/pack.mkv")],
            recorded_rows(&storage, episode).await,
            "episode {episode} records the disappearance",
        );
    }
}

#[tokio::test]
async fn delete_vanished_records_nothing_on_an_episode_another_file_still_backs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let pack = files
        .create(&sample("/pack.mkv"))
        .await
        .expect("create pack");
    files.attach(pack.id, &[e1, e2]).await.expect("attach pack");
    let single = files
        .create(&sample("/e1.mkv"))
        .await
        .expect("create single");
    files.attach(single.id, &[e1]).await.expect("attach single");

    let matched = files
        .delete_vanished(pack.id, &pack.path, at(2_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        vec![single],
        files.for_episode(e1).await.expect("e1 files"),
        "the first episode keeps its other file",
    );
    assert!(
        recorded(&storage, e1).await.is_empty(),
        "an episode that still has a file records no delete",
    );
    assert_eq!(
        vec![vanished(e2, "/pack.mkv")],
        recorded_rows(&storage, e2).await,
        "the episode left with no file records the disappearance",
    );
}

#[tokio::test]
async fn delete_vanished_writes_nothing_when_the_path_no_longer_matches() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let file = files.create(&sample("/x.mkv")).await.expect("create");
    files.attach(file.id, &[e1]).await.expect("attach");

    // Since it was read, the id came to name another file.
    let matched = files
        .delete_vanished(file.id, "/replaced.mkv", at(2_000))
        .await
        .expect("delete_vanished");

    assert!(!matched, "a replaced row matches nothing");
    assert_eq!(
        Some(file.clone()),
        files.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert_eq!(
        vec![e1],
        files.episode_ids(file.id).await.expect("links"),
        "and so do its links",
    );
    assert!(
        recorded(&storage, e1).await.is_empty(),
        "no stale disappearance is recorded",
    );
}

#[tokio::test]
async fn for_episode_empty_when_no_links() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    // A file with no attachments is invisible to every episode query.
    files
        .create(&sample("/unlinked.mkv"))
        .await
        .expect("create");
    assert!(files.for_episode(e1).await.expect("for e1").is_empty());
}

#[tokio::test]
async fn held_by_episodes_reads_each_file_once_with_every_episode_it_backs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let double = repo
        .create(&sample("/data/tv/s01e01-e02.mkv"))
        .await
        .expect("double");
    repo.attach(double.id, &[e1, e2]).await.expect("attach");
    let single = repo
        .create(&NewEpisodeFile {
            imported_at: at(2_000),
            ..sample("/data/tv/s01e01.mkv")
        })
        .await
        .expect("single");
    repo.attach(single.id, &[e1]).await.expect("attach");
    let held = |file: &EpisodeFile, episodes: &[i64]| HeldEpisodeFile {
        file: file.clone(),
        episodes: episodes.iter().copied().collect(),
    };

    assert_eq!(
        (
            vec![held(&single, &[e1]), held(&double, &[e1, e2])],
            vec![held(&double, &[e1, e2])],
            Vec::new(),
        ),
        (
            repo.held_by_episodes(&[e1, e2]).await.expect("both"),
            repo.held_by_episodes(&[e2]).await.expect("second"),
            repo.held_by_episodes(&[]).await.expect("none"),
        ),
        "newest first, a file backing both episodes once with both, also when one is asked",
    );
}

#[tokio::test]
async fn held_by_episodes_orders_files_imported_together_by_id_descending() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let repo = storage.episode_files();
    let first = repo.create(&sample("/data/tv/a.mkv")).await.expect("a");
    let second = repo.create(&sample("/data/tv/b.mkv")).await.expect("b");
    repo.attach(first.id, &[e1]).await.expect("attach a");
    repo.attach(second.id, &[e1]).await.expect("attach b");

    let ids: Vec<i64> = repo
        .held_by_episodes(&[e1])
        .await
        .expect("held")
        .into_iter()
        .map(|held| held.file.id)
        .collect();
    assert_eq!(
        vec![second.id, first.id],
        ids,
        "files imported at the same time come higher id first",
    );
}

#[test]
fn a_held_file_backs_exactly_only_its_own_episode_set() {
    let held = HeldEpisodeFile {
        file: EpisodeFile {
            id: 1,
            path: "/data/tv/s01e01-e02.mkv".to_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id: None,
        },
        episodes: BTreeSet::from([1, 2]),
    };
    assert_eq!(
        [true, false, false],
        [
            BTreeSet::from([1, 2]),
            BTreeSet::from([1]),
            BTreeSet::from([1, 2, 3])
        ]
        .map(|set| held.backs_exactly(&set)),
        "only the file's own episode set is backed exactly, not a subset or a superset",
    );
}

#[test]
fn a_held_file_backs_only_a_set_that_holds_every_episode_it_backs() {
    let held = HeldEpisodeFile {
        file: EpisodeFile {
            id: 1,
            path: "/data/tv/s01e01-e02.mkv".to_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: at(1),
            grab_id: None,
        },
        episodes: BTreeSet::from([1, 2]),
    };
    assert_eq!(
        [true, true, false, false],
        [
            BTreeSet::from([1, 2]),
            BTreeSet::from([1, 2, 3]),
            BTreeSet::from([1]),
            BTreeSet::from([2, 3])
        ]
        .map(|set| held.backs_only(&set)),
        "a file backs only a set holding each of its episodes, whatever else it holds",
    );
}

#[tokio::test]
async fn record_import_rolls_back_every_write_when_one_fails() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let superseded = files
        .create(&sample("/data/tv/Series/S01E01 720p.mkv"))
        .await
        .expect("the file the import supersedes");
    files.attach(superseded.id, &[e1]).await.expect("attach");
    sqlx::query(
        "CREATE TRIGGER refuse_monitor BEFORE UPDATE OF monitored ON seasons
             BEGIN SELECT RAISE(ABORT, 'monitor refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("fail the import's monitoring");

    let recorded = files
        .record_import(&NewEpisodeImport {
            file: sample("/data/tv/Series/S01E01-E02.mkv"),
            episode_ids: &[e1, e2],
            upgraded_episode_ids: &BTreeSet::from([e1]),
            superseded: std::slice::from_ref(&superseded),
            unlinked: &[],
            monitors_landed: true,
            settled: &[],
        })
        .await;
    let backing = (
        files.for_episode(e1).await.expect("e1 files"),
        files.for_episode(e2).await.expect("e2 files"),
    );
    let history = (
        storage.episode_history().by_episode(e1).await.expect("e1"),
        storage.episode_history().by_episode(e2).await.expect("e2"),
    );

    assert!(recorded.is_err(), "the refused monitor fails the import");
    assert_eq!(
        ((vec![superseded], Vec::new()), (Vec::new(), Vec::new())),
        (backing, history),
        "the superseded file still backs its episode and no history was written",
    );
}

#[tokio::test]
async fn record_import_refuses_the_name_of_a_superseded_file_no_longer_recorded() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, _e2) = two_episodes(&storage).await;
    let files = storage.episode_files();
    let name = "/data/tv/Series/S01E01 1080p.mkv";
    let held = files.create(&sample(name)).await.expect("the held file");
    files.attach(held.id, &[e1]).await.expect("attach");
    sqlx::query("DELETE FROM episode_files WHERE id = ?1")
        .bind(held.id)
        .execute(storage.pool().write())
        .await
        .expect("the operator keeps the file and deletes its row meanwhile");

    let refused = files
        .record_import(&NewEpisodeImport {
            file: sample(name),
            episode_ids: &[e1],
            upgraded_episode_ids: &BTreeSet::new(),
            superseded: std::slice::from_ref(&held),
            unlinked: &[],
            monitors_landed: false,
            settled: &[],
        })
        .await;

    assert!(
        matches!(refused, Err(StorageError::AlreadyExists(_))),
        "the name now holds a file that is not the episode's: {refused:?}",
    );
    assert_eq!(
        (Vec::new(), Vec::<EpisodeHistoryKind>::new()),
        (
            files.for_episode(e1).await.expect("e1 files"),
            history_kinds(&storage, e1).await
        ),
        "nothing is recorded",
    );
}

#[tokio::test]
async fn record_import_unlinks_a_shared_file_from_the_named_episodes_only() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let e3 = third_episode(&storage, e1).await;
    let files = storage.episode_files();
    let shared = files
        .create(&sample("/data/tv/Series/S01E01-E03 720p.mkv"))
        .await
        .expect("the shared file");
    files
        .attach(shared.id, &[e1, e2, e3])
        .await
        .expect("attach");

    let recorded = files
        .record_import(&NewEpisodeImport {
            file: sample("/data/tv/Series/S01E01-E02 1080p.mkv"),
            episode_ids: &[e1, e2],
            upgraded_episode_ids: &BTreeSet::from([e2]),
            superseded: &[],
            unlinked: &[EpisodeUnlink {
                file: shared.clone(),
                episodes: BTreeSet::from([e2]),
            }],
            monitors_landed: false,
            settled: &[],
        })
        .await
        .expect("record");

    assert_eq!(
        (
            vec![shared.clone()],
            vec![e1, e3],
            vec![e1, e2],
            vec![EpisodeHistoryKind::Imported],
            vec![EpisodeHistoryKind::Upgraded],
            BTreeSet::new(),
        ),
        (
            files.for_episode(e3).await.expect("e3 files"),
            files.episode_ids(shared.id).await.expect("shared links"),
            files
                .episode_ids(recorded.file.id)
                .await
                .expect("landed links"),
            history_kinds(&storage, e1).await,
            history_kinds(&storage, e2).await,
            recorded.removed_superseded_ids,
        ),
        "the shared file keeps its row, its other episode and the landed one it stays for, \
             losing only its link to the named one, whose history reads upgraded",
    );
}

#[tokio::test]
async fn an_unlink_matches_the_shared_file_on_its_id_and_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (e1, e2) = two_episodes(&storage).await;
    let e3 = third_episode(&storage, e1).await;
    let files = storage.episode_files();
    let shared = files
        .create(&sample("/data/tv/Series/S01E02-E03 720p.mkv"))
        .await
        .expect("the shared file");
    files.attach(shared.id, &[e2, e3]).await.expect("attach");
    sqlx::query("UPDATE episode_files SET path = ?1 WHERE id = ?2")
        .bind("/data/tv/Series/S01E02-E03 720p moved.mkv")
        .bind(shared.id)
        .execute(storage.pool().write())
        .await
        .expect("move the shared file after it was read");
    let landed = sample("/data/tv/Series/S01E01-E02 1080p.mkv");
    let settled = [CopySettled::KeptBeside {
        landed: landed.path.clone(),
        beside: "/data/tv/Series/S01E01 480p.mkv".to_owned(),
    }];

    let recorded = files
        .record_import(&NewEpisodeImport {
            file: landed,
            episode_ids: &[e1, e2],
            upgraded_episode_ids: &BTreeSet::from([e2]),
            superseded: &[],
            unlinked: &[EpisodeUnlink {
                file: shared.clone(),
                episodes: BTreeSet::from([e2]),
            }],
            monitors_landed: false,
            settled: &settled,
        })
        .await
        .expect("record");

    assert_eq!(
        (
            vec![e2, e3],
            vec![e1, e2],
            Vec::<String>::new(),
            Vec::<String>::new(),
        ),
        (
            files.episode_ids(shared.id).await.expect("shared links"),
            files
                .episode_ids(recorded.file.id)
                .await
                .expect("landed links"),
            copy_settled_reasons(&storage, e1).await,
            copy_settled_reasons(&storage, e2).await,
        ),
        "a shared file whose path changed since it was read keeps every link, and the \
             landing writes no copy_settled event",
    );
}

// Returns a third episode of the season, unmonitored like `episodes` and the season.
async fn unmonitored_season(storage: &Storage, episodes: &[i64]) -> i64 {
    let first = storage
        .episodes()
        .by_id(episodes[0])
        .await
        .expect("by_id")
        .expect("the episode");
    let third = storage
        .episodes()
        .create(&NewEpisode {
            series_id: first.series_id,
            season_id: first.season_id,
            number: 3,
            absolute_number: Some(3),
            title: None,
            aired_at: Some(at(300)),
            monitored: true,
        })
        .await
        .expect("e3");
    storage
        .seasons()
        .set_monitored_with_episodes(first.season_id, false)
        .await
        .expect("unmonitor the season");
    third.id
}

async fn monitored_episodes(storage: &Storage, episodes: &[i64]) -> Vec<bool> {
    let mut monitored = Vec::new();
    for &episode in episodes {
        monitored.push(
            storage
                .episodes()
                .by_id(episode)
                .await
                .expect("by_id")
                .expect("the episode")
                .monitored,
        );
    }
    monitored
}

async fn season_monitored(storage: &Storage, episode: i64) -> bool {
    let season_id = storage
        .episodes()
        .by_id(episode)
        .await
        .expect("by_id")
        .expect("the episode")
        .season_id;
    storage
        .seasons()
        .by_id(season_id)
        .await
        .expect("by_id")
        .expect("the season")
        .monitored
}

async fn third_episode(storage: &Storage, sibling: i64) -> i64 {
    let sibling = storage
        .episodes()
        .by_id(sibling)
        .await
        .expect("sibling reads")
        .expect("the sibling");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: sibling.series_id,
            season_id: sibling.season_id,
            number: 3,
            absolute_number: Some(3),
            title: None,
            aired_at: Some(at(300)),
            monitored: true,
        })
        .await
        .expect("e3")
        .id
}

async fn history_kinds(storage: &Storage, episode_id: i64) -> Vec<EpisodeHistoryKind> {
    recorded(storage, episode_id)
        .await
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

async fn landed_grab(storage: &Storage) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: "rid-landed".to_owned(),
            title: "Breaking.Bad.S01E01.1080p.WEB-DL".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some("hash-landed".to_owned()),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Imported,
            grabbed_at: 50,
        })
        .await
        .expect("grab")
        .id
}

async fn record_move(storage: &Storage, relocation: EpisodeRelocation) -> bool {
    storage
        .episode_files()
        .record_settled(&SettledEpisodeCopy {
            change: EpisodeCopyChange::Relocated(&[relocation]),
            episode_ids: &[],
            settled: &[],
            at: at(200),
        })
        .await
        .expect("record")
}

async fn two_episodes(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/tv".to_owned(),
            media_type: MediaType::Tv,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Test".to_owned(),
                media_type: MediaType::Tv,
                allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                preferred_order: vec![QualityTier::WebDl1080p],
                upgrade_allowed: true,
                cutoff: QualityTier::WebDl1080p,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(1_u32).expect("tvdb"),
            tmdb_id: None,
            imdb_id: None,
            title: "Series".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status: SeriesStatus::Continuing,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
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
    let e1 = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 1,
            absolute_number: Some(1),
            title: None,
            aired_at: Some(at(100)),
            monitored: true,
        })
        .await
        .expect("e1");
    let e2 = storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 2,
            absolute_number: Some(2),
            title: None,
            aired_at: Some(at(200)),
            monitored: true,
        })
        .await
        .expect("e2");
    (e1.id, e2.id)
}

fn sample(path: &str) -> NewEpisodeFile {
    test_util::episode_file(
        path.to_owned(),
        8_000_000_000,
        Some(QualityTier::WebDl1080p),
        Some(r#"{"release":"x"}"#.to_owned()),
        at(1_000),
    )
}

fn deleted(episode_id: i64) -> NewEpisodeHistory {
    NewEpisodeHistory {
        episode_id,
        kind: EpisodeHistoryKind::Deleted,
        release_title: None,
        quality: Some(QualityTier::WebDl1080p),
        error: None,
        grab_id: None,
        created_at: at(2_000),
    }
}

fn vanished(episode_id: i64, path: &str) -> NewEpisodeHistory {
    NewEpisodeHistory {
        episode_id,
        kind: EpisodeHistoryKind::Deleted,
        release_title: Some(format!("file disappeared outside cider: {path}")),
        quality: Some(QualityTier::WebDl1080p),
        error: None,
        grab_id: None,
        created_at: at(2_000),
    }
}

// `episode_id`'s history read back as the inputs that wrote it — everything but the insert-assigned `id`, and the `grab_id` a read does not return.
async fn recorded_rows(storage: &Storage, episode_id: i64) -> Vec<NewEpisodeHistory> {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history reads back")
        .into_iter()
        .map(|row| NewEpisodeHistory {
            episode_id: row.episode_id,
            kind: row.kind,
            release_title: row.release_title,
            quality: row.quality,
            error: row.error,
            grab_id: None,
            created_at: row.created_at,
        })
        .collect()
}

async fn recorded(storage: &Storage, episode_id: i64) -> Vec<RecordedRow> {
    storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history reads back")
        .into_iter()
        .map(|row| RecordedRow {
            kind: row.kind,
            quality: row.quality,
            created_at: row.created_at,
        })
        .collect()
}
