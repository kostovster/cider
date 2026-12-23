#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use cider_core::{GrabStatus, GrabTargetKind, MediaType};

use super::{
    GrabRecord, GrabTarget, GrabbedBy, MatcherVersion, NewGrab, OpenDownload, OpenGrabTarget,
    RetryScope,
};
use crate::error::StorageError;
use crate::repo::{NewEpisode, NewSeason};
use crate::storage::Storage;
use crate::test_util::{Placement, TestStorage, at, new_series, seed_title, storage};
use std::collections::{BTreeSet, HashMap, HashSet};

#[tokio::test]
async fn a_grab_row_with_an_unknown_status_fails_to_decode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let grab = storage
        .grab_history()
        .insert(&sample("rid-unknown"))
        .await
        .expect("insert");
    sqlx::query("UPDATE grab_history SET status = 'downloading' WHERE id = ?1")
        .bind(grab.id)
        .execute(storage.pool().write())
        .await
        .expect("the status is rewritten");

    let read = storage.grab_history().by_id(grab.id).await;

    assert!(
        matches!(read, Err(StorageError::MalformedData(_))),
        "a status the lifecycle never writes is malformed data, read as {read:?}",
    );
}

#[tokio::test]
async fn a_grab_records_the_indexer_one_indexer_carries_its_label_for() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (4, 'primary', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 10, 1),
                    (5, 'shared', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 20, 2),
                    (6, 'shared', 'torznab', 'http://c.example/', '[\"2040\"]', 1, 30, 3)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the indexers are seeded");
    for label in [Some("primary"), Some("shared"), Some("gone"), None] {
        let grab = NewGrab {
            indexer: label.map(str::to_owned),
            ..sample(&format!("rid-{label:?}"))
        };
        storage.grab_history().insert(&grab).await.expect("insert");
    }

    let recorded: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT indexer_id FROM grab_history ORDER BY id")
            .fetch_all(storage.pool().read())
            .await
            .expect("the indexer ids read");
    assert_eq!(
        vec![Some(4), None, None, None],
        recorded,
        "only a label exactly one indexer carries records that indexer's id",
    );
}

#[tokio::test]
async fn imported_grabs_are_counted_by_the_indexer_they_were_recorded_on() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(
        "INSERT INTO indexers (id, name, kind, url, categories, enabled, priority, created_at)
             VALUES (4, 'primary', 'torznab', 'http://a.example/', '[\"2040\"]', 1, 10, 1),
                    (5, 'other', 'torznab', 'http://b.example/', '[\"2040\"]', 1, 20, 2)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the indexers are seeded");
    for (label, status) in [
        ("primary", GrabStatus::Imported),
        ("primary", GrabStatus::Imported),
        ("primary", GrabStatus::Failed),
        ("primary", GrabStatus::Grabbed),
        ("other", GrabStatus::Failed),
        ("gone", GrabStatus::Imported),
    ] {
        let grab = NewGrab {
            indexer: Some(label.to_owned()),
            status,
            ..sample(&format!("rid-{label}-{}", status.as_str()))
        };
        storage.grab_history().insert(&grab).await.expect("insert");
    }

    let counted = storage
        .grab_history()
        .imported_by_indexer()
        .await
        .expect("the imports are counted");
    assert_eq!(
        HashMap::from([(4, 2)]),
        counted,
        "only imported grabs count, each under the indexer it was recorded on",
    );
}

#[tokio::test]
async fn a_grab_row_cannot_name_two_titles() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for (kind, id) in [(GrabTargetKind::Movie, 7), (GrabTargetKind::Album, 5)] {
        seed_title(&storage, GrabTarget { kind, id }).await;
    }
    let mut refusals = Vec::new();
    for (table, row) in [
        (
            "grab_history",
            "INSERT INTO grab_history
                     (release_id, title, download_client, status, grabbed_at, movie_id, album_id)
                 VALUES ('rid', 'Release', 1, 'grabbed', 1, 7, 5)",
        ),
        (
            "download_blocklist",
            "INSERT INTO download_blocklist
                     (release_id, reason, blocklisted_at, movie_id, album_id)
                 VALUES ('rid', 'unusable', 1, 7, 5)",
        ),
        (
            "grab_refusal",
            "INSERT INTO grab_refusal (release_id, reason, refused_at, movie_id, album_id)
                 VALUES ('rid', 'refused', 1, 7, 5)",
        ),
    ] {
        let refused = sqlx::query(row)
            .execute(storage.pool().write())
            .await
            .expect_err("a row naming a movie and an album is refused");
        refusals.push(refused.to_string().contains(&format!("{table}_one_target")));
    }
    assert_eq!(
        vec![true; 3],
        refusals,
        "each table's CHECK refuses a row naming two titles",
    );
}

async fn plan_searches(storage: &Storage, query: &str) -> bool {
    let steps: Vec<(i64, i64, i64, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
            .fetch_all(storage.pool().read())
            .await
            .expect("the query plan reads");
    steps
        .iter()
        .filter(|(_, _, _, detail)| detail.contains("grab_history"))
        .all(|(_, _, _, detail)| detail.starts_with("SEARCH"))
}

#[tokio::test]
async fn the_client_handle_and_target_reads_use_an_index() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mut searched = Vec::new();
    for query in [
        "SELECT id FROM grab_history WHERE download_client = ?1 AND external_id = ?2
             ORDER BY grabbed_at DESC, id DESC LIMIT 1",
        "SELECT id FROM grab_history WHERE external_id IN (?1, ?2)",
        "SELECT id FROM grab_history
             WHERE (movie_id = ?1 OR series_id = ?2 OR album_id = ?3) AND status = ?4",
        "SELECT id FROM grab_history WHERE album_id = ?1 AND matcher_version >= ?2",
    ] {
        searched.push((query, plan_searches(&storage, query).await));
    }
    assert_eq!(
        searched
            .iter()
            .map(|(query, _)| (*query, true))
            .collect::<Vec<_>>(),
        searched,
        "every read by client handle or by title searches an index",
    );
}

fn sample(release_id: &str) -> NewGrab {
    NewGrab {
        release_id: release_id.to_owned(),
        title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
        indexer: Some("primary".to_owned()),
        download_client: 1,
        external_id: Some("deadbeef".to_owned()),
        target: Some("movies".to_owned()),
        media_target: None,
        by: GrabbedBy::Cider,
        status: GrabStatus::Grabbed,
        grabbed_at: 100,
    }
}

#[tokio::test]
async fn a_grab_keeps_who_chose_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let episode = seed_an_episode(&storage).await;
    let chosen = [
        GrabbedBy::Operator { episode_id: None },
        GrabbedBy::Operator {
            episode_id: Some(episode),
        },
        GrabbedBy::Cider,
    ];
    let mut stored = Vec::new();
    for by in chosen {
        let id = repo
            .insert(&NewGrab {
                by,
                ..sample("rid-1")
            })
            .await
            .expect("insert")
            .id;
        stored.push(
            repo.by_id(id)
                .await
                .expect("the grab reads")
                .expect("the grab is stored")
                .by,
        );
    }

    assert_eq!(
        chosen.to_vec(),
        stored,
        "a pick from a release list reads back as the operator's, with the episode whose list \
             it was, any other as cider's",
    );
}

#[tokio::test]
async fn a_pick_of_an_episode_that_is_gone_stays_the_operator_s_and_names_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episode = seed_an_episode(&storage).await;
    let picked = storage
        .grab_history()
        .insert(&NewGrab {
            by: GrabbedBy::Operator {
                episode_id: Some(episode),
            },
            ..sample("rid-1")
        })
        .await
        .expect("insert");
    sqlx::query("DELETE FROM episodes WHERE id = ?1")
        .bind(episode)
        .execute(storage.pool().write())
        .await
        .expect("the episode goes");

    let read = storage
        .grab_history()
        .by_id(picked.id)
        .await
        .expect("the grab reads")
        .expect("the grab is kept");

    assert_eq!(
        GrabbedBy::Operator { episode_id: None },
        read.by,
        "the grab outlives the episode it was picked for",
    );
}

async fn seed_an_episode(storage: &Storage) -> i64 {
    let placement = Placement::on_seeded_profile(storage, MediaType::Tv, "/data/tv").await;
    let series = storage
        .series()
        .create(&new_series(81_189, "Breaking Bad", placement))
        .await
        .expect("the series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 3,
            monitored: true,
        })
        .await
        .expect("the season");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: series.id,
            season_id: season.id,
            number: 7,
            absolute_number: None,
            title: None,
            aired_at: None,
            monitored: true,
        })
        .await
        .expect("the episode")
        .id
}

#[test]
fn only_the_open_status_reads_as_non_terminal() {
    let statuses = [
        GrabStatus::Grabbed,
        GrabStatus::Imported,
        GrabStatus::Failed,
    ];

    assert_eq!(
        [false, true, true],
        statuses.map(|status| GrabRecord {
            status,
            ..decoded_sample()
        }
        .is_terminal()),
        "a grabbed row is the one open state",
    );
}

#[test]
fn only_the_failed_status_reads_as_failed() {
    let statuses = [
        GrabStatus::Grabbed,
        GrabStatus::Imported,
        GrabStatus::Failed,
    ];

    assert_eq!(
        [false, false, true],
        statuses.map(|status| GrabRecord {
            status,
            ..decoded_sample()
        }
        .is_failed()),
        "only a retired grab reads as failed",
    );
}

fn decoded_sample() -> GrabRecord {
    GrabRecord {
        id: 1,
        release_id: "rid-1".to_owned(),
        title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
        indexer: None,
        download_client: 1,
        external_id: Some("deadbeef".to_owned()),
        target: None,
        media_target: None,
        by: GrabbedBy::Cider,
        status: GrabStatus::Grabbed,
        grabbed_at: 100,
        last_progress_at: None,
        last_waiting_at: None,
        failure_reason: None,
    }
}

#[tokio::test]
async fn a_hand_import_settles_an_open_or_failed_grab_as_imported_and_clears_its_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut ids = Vec::new();
    for (release, status) in [
        ("open", GrabStatus::Grabbed),
        ("failed", GrabStatus::Failed),
        ("done", GrabStatus::Imported),
    ] {
        let grab = repo
            .insert(&NewGrab {
                status,
                ..sample(release)
            })
            .await
            .expect("insert");
        ids.push(grab.id);
    }
    sqlx::query("UPDATE grab_history SET failure_reason = 'refused' WHERE id = ?1")
        .bind(ids[1])
        .execute(storage.pool().write())
        .await
        .expect("record a reason");
    for id in &ids {
        repo.mark_imported_by_hand(*id, 1_000)
            .await
            .expect("settle");
    }
    repo.mark_imported_by_hand(ids[2] + 100, 1_000)
        .await
        .expect("an absent id is a no-op");

    let mut settled = Vec::new();
    for id in &ids {
        let grab = repo.by_id(*id).await.expect("read").expect("row");
        settled.push((grab.status, grab.failure_reason));
    }
    assert_eq!(
        vec![(GrabStatus::Imported, None); 3],
        settled,
        "an open and a failed grab settle as imported with no failure reason; an \
             imported grab stays imported",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_open_downloads_are_the_enabled_clients_open_grabs_with_a_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(
        "INSERT INTO download_clients (id, name, kind, url, auth_kind, enabled, created_at)
             VALUES (1, 'on', 'qbittorrent', 'http://a.example/', 'subnet', 1, 1),
                    (2, 'off', 'qbittorrent', 'http://b.example/', 'subnet', 0, 1)",
    )
    .execute(storage.pool().write())
    .await
    .expect("the clients are seeded");
    let repo = storage.grab_history();
    let before = repo.newest_id().await.expect("no grab yet");
    for (client, handle, status) in [
        (1, Some("open"), GrabStatus::Grabbed),
        (1, None, GrabStatus::Grabbed),
        (1, Some("done"), GrabStatus::Imported),
        (2, Some("switched-off"), GrabStatus::Grabbed),
    ] {
        let grab = NewGrab {
            download_client: client,
            external_id: handle.map(str::to_owned),
            status,
            ..sample(&format!("rid-{client}-{handle:?}"))
        };
        repo.insert(&grab).await.expect("insert");
    }

    assert_eq!(
        (
            0,
            4,
            vec![OpenDownload {
                grab_id: 1,
                download_client: 1,
                external_id: "open".to_owned(),
            }],
        ),
        (
            before,
            repo.newest_id().await.expect("the newest grab"),
            repo.open_downloads().await.expect("the open downloads"),
        ),
        "no grab reads 0, and only the open grab with a handle on an enabled client is a \
             download",
    );
}

#[tokio::test]
async fn open_grab_targets_projects_open_typed_grabs_only() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 9,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 8,
        },
    )
    .await;
    let repo = storage.grab_history();

    let mut movie_grab = sample("rid-movie");
    movie_grab.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    });
    movie_grab.external_id = Some("hash-movie".to_owned());
    repo.insert(&movie_grab).await.expect("movie grab");

    let mut album_grab = sample("rid-album");
    album_grab.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Album,
        id: 9,
    });
    album_grab.external_id = Some("hash-album".to_owned());
    repo.insert(&album_grab).await.expect("album grab");

    // A terminal (imported) grab is no longer downloading — excluded.
    let mut terminal = sample("rid-done");
    terminal.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 8,
    });
    terminal.external_id = Some("hash-done".to_owned());
    terminal.status = GrabStatus::Imported;
    repo.insert(&terminal).await.expect("terminal grab");

    // An untargeted open grab (raw /api/grab, no library entity) — excluded.
    let mut untargeted = sample("rid-untargeted");
    untargeted.media_target = None;
    repo.insert(&untargeted).await.expect("untargeted grab");

    let targets: BTreeSet<OpenGrabTarget> = repo
        .open_grab_targets()
        .await
        .expect("open grab targets")
        .into_iter()
        .collect();
    let expected: BTreeSet<OpenGrabTarget> = [
        OpenGrabTarget {
            kind: GrabTargetKind::Movie,
            target_id: 7,
            external_id: Some("hash-movie".to_owned()),
        },
        OpenGrabTarget {
            kind: GrabTargetKind::Album,
            target_id: 9,
            external_id: Some("hash-album".to_owned()),
        },
    ]
    .into_iter()
    .collect();
    assert_eq!(
        expected, targets,
        "only the two open, typed grabs are projected with their handles",
    );
}

#[tokio::test]
async fn fresh_grab_has_no_last_progress_then_touch_records_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let created = repo.insert(&sample("rid-prog")).await.expect("insert");
    assert_eq!(
        None, created.last_progress_at,
        "a freshly recorded grab has not yet been observed making progress",
    );

    // The poll observes a downloaded-bytes increase and stamps the timestamp.
    repo.touch_progress(1, "deadbeef", 500)
        .await
        .expect("touch_progress");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(500), loaded.last_progress_at);

    // A later observed increase advances it.
    repo.touch_progress(1, "deadbeef", 750)
        .await
        .expect("touch_progress");
    let advanced = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(750), advanced.last_progress_at);
}

#[tokio::test]
async fn touch_progress_stamps_every_open_grab_sharing_the_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut first = sample("rid-old");
    first.external_id = Some("hash-shared".to_owned());
    first.grabbed_at = 100;
    let first = repo.insert(&first).await.expect("first");
    let mut second = sample("rid-new");
    second.external_id = Some("hash-shared".to_owned());
    second.grabbed_at = 200;
    let second = repo.insert(&second).await.expect("second");

    repo.touch_progress(1, "hash-shared", 999)
        .await
        .expect("touch_progress");

    let mut stamps = Vec::new();
    for id in [first.id, second.id] {
        stamps.push(
            repo.by_id(id)
                .await
                .expect("by_id")
                .expect("some")
                .last_progress_at,
        );
    }
    assert_eq!(
        vec![Some(999), Some(999)],
        stamps,
        "both open grabs on the one download see its progress, so the older is never judged stalled",
    );
}

#[tokio::test]
async fn touch_waiting_stamps_every_open_grab_sharing_the_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut first = sample("rid-old");
    first.external_id = Some("hash-shared".to_owned());
    first.grabbed_at = 100;
    let first = repo.insert(&first).await.expect("first");
    let mut second = sample("rid-new");
    second.external_id = Some("hash-shared".to_owned());
    second.grabbed_at = 200;
    let second = repo.insert(&second).await.expect("second");

    repo.touch_waiting(1, "hash-shared", 999)
        .await
        .expect("touch_waiting");

    let mut stamps = Vec::new();
    for id in [first.id, second.id] {
        stamps.push(
            repo.by_id(id)
                .await
                .expect("by_id")
                .expect("some")
                .last_waiting_at,
        );
    }
    assert_eq!(
        vec![Some(999), Some(999)],
        stamps,
        "a paused download restarts the stall clock of every open grab on it",
    );
}

#[tokio::test]
async fn the_progress_stamps_skip_a_retired_grab_on_the_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut open = sample("rid-open");
    open.external_id = Some("hash-shared".to_owned());
    open.grabbed_at = 100;
    let open = repo.insert(&open).await.expect("open");
    let mut retired = sample("rid-retired");
    retired.external_id = Some("hash-shared".to_owned());
    retired.grabbed_at = 200;
    retired.status = GrabStatus::Failed;
    let retired = repo.insert(&retired).await.expect("retired");

    repo.touch_progress(1, "hash-shared", 500)
        .await
        .expect("touch_progress");
    repo.touch_waiting(1, "hash-shared", 600)
        .await
        .expect("touch_waiting");

    let mut stamps = Vec::new();
    for id in [open.id, retired.id] {
        let row = repo.by_id(id).await.expect("by_id").expect("some");
        stamps.push((row.last_progress_at, row.last_waiting_at));
    }
    assert_eq!(
        vec![(Some(500), Some(600)), (None, None)],
        stamps,
        "the open grab takes both stamps; the newer retired one on the same download takes none",
    );
}

#[tokio::test]
async fn touch_progress_for_unknown_handle_is_a_noop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .grab_history()
        .touch_progress(1, "never-grabbed", 100)
        .await
        .expect("touch on a handle cider never grabbed is a quiet no-op");
}

#[tokio::test]
async fn a_waiting_read_is_kept_apart_from_download_progress() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let created = repo.insert(&sample("rid-wait")).await.expect("insert");

    repo.touch_progress(1, "deadbeef", 500)
        .await
        .expect("touch_progress");
    repo.touch_waiting(1, "deadbeef", 900)
        .await
        .expect("touch_waiting");

    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(
        (Some(500), Some(900)),
        (loaded.last_progress_at, loaded.last_waiting_at),
        "reading the grab waiting never moves when its bytes last advanced",
    );
}

#[tokio::test]
async fn an_open_grab_takes_its_timeout_retry_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    repo.insert(&sample("rid-retry")).await.expect("insert");
    let mut retired = sample("rid-retired");
    retired.external_id = Some("hash-retired".to_owned());
    retired.status = GrabStatus::Failed;
    repo.insert(&retired).await.expect("insert retired");

    let taken = [
        repo.take_timeout_retry(1, "deadbeef", 100)
            .await
            .expect("first"),
        repo.take_timeout_retry(1, "deadbeef", 200)
            .await
            .expect("second"),
        repo.take_timeout_retry(1, "hash-retired", 100)
            .await
            .expect("retired"),
        repo.take_timeout_retry(1, "never-grabbed", 100)
            .await
            .expect("unknown"),
    ];
    assert_eq!(
        [true, false, false, false],
        taken,
        "only an open grab takes its retry, and only once",
    );
}

#[tokio::test]
async fn insert_then_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let created = repo.insert(&sample("rid-1")).await.expect("insert");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("rid-1", loaded.release_id);
    assert_eq!(Some("deadbeef".to_owned()), loaded.external_id);
    assert_eq!(None, loaded.media_target, "no typed target on this sample");
}

#[tokio::test]
async fn list_orders_most_recent_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut older = sample("old");
    older.grabbed_at = 100;
    let older = repo.insert(&older).await.expect("older");
    let mut newer = sample("new");
    newer.grabbed_at = 200;
    let newer = repo.insert(&newer).await.expect("newer");

    let listed = repo.list().await.expect("list");
    assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
}

#[tokio::test]
async fn by_id_absent_is_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(
        None,
        storage.grab_history().by_id(9_999).await.expect("by_id"),
    );
}

#[tokio::test]
async fn typed_target_round_trips() {
    // A grab recorded for movie row 23 round-trips its typed target through
    // the `movie_id` column.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        },
    )
    .await;
    let repo = storage.grab_history();
    let mut grab = sample("rid-target");
    grab.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 23,
    });
    let created = repo.insert(&grab).await.expect("insert");
    assert_eq!(
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        }),
        created.media_target,
    );
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created.media_target, loaded.media_target);
}

#[tokio::test]
async fn by_external_id_returns_latest_grab_for_a_handle() {
    // The import loop resolves a completed download to its target by the
    // client-side handle; a re-grab onto the same handle must resolve to the
    // most recent recorded target.
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        },
    )
    .await;
    let repo = storage.grab_history();
    let mut first = sample("rid-first");
    first.external_id = Some("hash-shared".to_owned());
    first.grabbed_at = 100;
    first.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    });
    repo.insert(&first).await.expect("first");
    let mut second = sample("rid-second");
    second.external_id = Some("hash-shared".to_owned());
    second.grabbed_at = 200;
    second.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 23,
    });
    repo.insert(&second).await.expect("second");

    let found = repo
        .by_external_id("hash-shared")
        .await
        .expect("by_external_id")
        .expect("some");
    assert_eq!("rid-second", found.release_id, "newest grab wins");
    assert_eq!(
        Some(GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 23,
        }),
        found.media_target,
    );

    assert_eq!(
        None,
        repo.by_external_id("nonexistent")
            .await
            .expect("by_external_id"),
    );
}

#[tokio::test]
async fn media_targets_for_resolves_the_latest_target_per_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 1,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: 9,
        },
    )
    .await;
    let repo = storage.grab_history();

    // A handle whose grab targets a movie.
    let mut movie = sample("rid-movie");
    movie.external_id = Some("h-movie".to_owned());
    movie.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    });
    repo.insert(&movie).await.expect("movie grab");

    // A re-grabbed handle: the older grab targets a movie, the newer a
    // series — the newest must win, matching `by_external_id`.
    let mut old = sample("rid-old");
    old.external_id = Some("h-regrab".to_owned());
    old.grabbed_at = 100;
    old.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 1,
    });
    repo.insert(&old).await.expect("old grab");
    let mut new = sample("rid-new");
    new.external_id = Some("h-regrab".to_owned());
    new.grabbed_at = 200;
    new.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Series,
        id: 9,
    });
    repo.insert(&new).await.expect("new grab");

    // A raw-search grab with no typed target is not resolvable.
    let mut raw = sample("rid-raw");
    raw.external_id = Some("h-raw".to_owned());
    raw.media_target = None;
    repo.insert(&raw).await.expect("raw grab");

    let resolved = repo
        .media_targets_for(&[
            "h-movie".to_owned(),
            "h-regrab".to_owned(),
            "h-raw".to_owned(),
            "h-never".to_owned(),
        ])
        .await
        .expect("media_targets_for");

    assert_eq!(
        Some(&GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        }),
        resolved.get("h-movie"),
    );
    assert_eq!(
        Some(&GrabTarget {
            kind: GrabTargetKind::Series,
            id: 9,
        }),
        resolved.get("h-regrab"),
        "the newest grab for a re-grabbed handle wins",
    );
    assert!(
        !resolved.contains_key("h-raw"),
        "a grab with no typed target is absent from the map",
    );
    assert!(
        !resolved.contains_key("h-never"),
        "a handle cider never grabbed is absent from the map",
    );
    assert_eq!(2, resolved.len());
}

#[tokio::test]
async fn media_targets_for_empty_slice_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let resolved = storage
        .grab_history()
        .media_targets_for(&[])
        .await
        .expect("media_targets_for");
    assert!(resolved.is_empty());
}

#[tokio::test]
async fn mark_status_transitions_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let created = repo.insert(&sample("rid-mark")).await.expect("insert");
    assert_eq!(GrabStatus::Grabbed, created.status);
    repo.mark_status(created.id, GrabStatus::Imported, 1_000)
        .await
        .expect("mark_status");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(GrabStatus::Imported, loaded.status);
}

#[tokio::test]
async fn mark_status_for_unknown_id_is_a_noop() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .grab_history()
        .mark_status(9_999, GrabStatus::Failed, 1_000)
        .await
        .expect("marking an absent id is a quiet no-op");
}

async fn finished_at(storage: &Storage, id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT finished_at FROM grab_history WHERE id = ?1")
        .bind(id)
        .fetch_one(storage.pool().read())
        .await
        .expect("the grab reads")
}

async fn insert_open_on(storage: &Storage, handle: &str) -> i64 {
    let mut grab = sample(&format!("rid-{handle}"));
    grab.external_id = Some(handle.to_owned());
    storage
        .grab_history()
        .insert(&grab)
        .await
        .expect("insert")
        .id
}

#[tokio::test]
async fn each_writer_that_ends_a_grab_dates_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut ids = Vec::new();
    for handle in [
        "h-status",
        "h-handle",
        "h-fail-handle",
        "h-fail-id",
        "h-hand",
    ] {
        ids.push(insert_open_on(&storage, handle).await);
    }

    repo.mark_status(ids[0], GrabStatus::Imported, 201)
        .await
        .expect("mark_status");
    repo.mark_imported_by_client_handle(1, "h-handle", None, 202)
        .await
        .expect("mark_imported_by_client_handle");
    repo.fail_by_client_handle(1, "h-fail-handle", "stalled", 203)
        .await
        .expect("fail_by_client_handle");
    repo.fail_by_id(ids[3], "vanished", 204)
        .await
        .expect("fail_by_id");
    repo.mark_imported_by_hand(ids[4], 205)
        .await
        .expect("mark_imported_by_hand");
    let mut ended = Vec::new();
    for id in &ids {
        ended.push(finished_at(&storage, *id).await);
    }

    assert_eq!(
        vec![Some(201), Some(202), Some(203), Some(204), Some(205)],
        ended,
        "each writer that ends a grab dates it at the time it was given",
    );
}

#[tokio::test]
async fn a_write_that_ends_no_grab_keeps_its_end() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let id = insert_open_on(&storage, "h-ended").await;
    repo.mark_imported_by_client_handle(1, "h-ended", None, 300)
        .await
        .expect("import");

    repo.fail_by_client_handle(1, "h-ended", "stalled", 400)
        .await
        .expect("a terminal grab is not retired");
    repo.fail_by_id(id, "vanished", 500)
        .await
        .expect("a terminal grab is not retired");
    repo.mark_imported_by_client_handle(1, "h-ended", None, 600)
        .await
        .expect("a terminal grab is not flipped");

    assert_eq!(
        Some(300),
        finished_at(&storage, id).await,
        "a write that ends no grab keeps the end it has",
    );
}

#[tokio::test]
async fn a_hand_import_of_a_failed_grab_dates_it_anew() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let id = insert_open_on(&storage, "h-refused").await;
    repo.fail_by_id(id, "matched no track", 300)
        .await
        .expect("retire");

    repo.mark_imported_by_hand(id, 400)
        .await
        .expect("hand import");

    assert_eq!(
        Some(400),
        finished_at(&storage, id).await,
        "a failed grab imported by hand ends again at the hand import",
    );
}

#[tokio::test]
async fn stuck_lists_open_grabs_whose_bytes_have_not_moved_since_the_bound() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut stuck = sample("rid-stuck");
    stuck.external_id = Some("h-stuck".to_owned());
    stuck.grabbed_at = 100;
    let stuck = repo.insert(&stuck).await.expect("insert").id;
    let mut moving = sample("rid-moving");
    moving.external_id = Some("h-moving".to_owned());
    moving.grabbed_at = 100;
    repo.insert(&moving).await.expect("insert");
    repo.touch_progress(1, "h-moving", 900)
        .await
        .expect("progress");
    let mut fresh = sample("rid-fresh");
    fresh.external_id = Some("h-fresh".to_owned());
    fresh.grabbed_at = 900;
    repo.insert(&fresh).await.expect("insert");

    let listed = repo.stuck(500).await.expect("stuck");

    assert_eq!(
        vec![super::StuckGrab {
            grab_id: stuck,
            title: "The.Matrix.1999.1080p.WEB-DL-FLUX".to_owned(),
            target: None,
            client: None,
            external_id: Some("h-stuck".to_owned()),
            grabbed_at: 100,
            last_progress_at: None,
        }],
        listed,
        "an open grab is stuck when its bytes last moved, or it was grabbed, before \
             the bound",
    );
}

#[tokio::test]
async fn for_target_lists_the_targets_grabs_in_every_status_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 8,
        },
    )
    .await;
    let repo = storage.grab_history();
    let movie = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 7,
    };
    for (release_id, status, grabbed_at) in [
        ("rid-old", GrabStatus::Failed, 1_000),
        ("rid-new", GrabStatus::Grabbed, 3_000),
        ("rid-mid", GrabStatus::Imported, 2_000),
    ] {
        let mut grab = sample(release_id);
        grab.media_target = Some(movie);
        grab.status = status;
        grab.grabbed_at = grabbed_at;
        repo.insert(&grab).await.expect("target grab");
    }
    let mut other = sample("rid-other-kind");
    other.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Album,
        id: 7,
    });
    repo.insert(&other).await.expect("same id, other kind");
    repo.insert(&sample("rid-untargeted"))
        .await
        .expect("untargeted grab");

    let found: Vec<String> = repo
        .for_target(GrabTargetKind::Movie, 7)
        .await
        .expect("query")
        .into_iter()
        .map(|grab| grab.release_id)
        .collect();
    assert_eq!(
        vec!["rid-new", "rid-mid", "rid-old"],
        found,
        "every status of this target only, newest first",
    );
    assert!(
        repo.for_target(GrabTargetKind::Movie, 8)
            .await
            .expect("query")
            .is_empty(),
        "a target with no grab has none",
    );
}

#[tokio::test]
async fn failing_a_grab_records_the_reason_and_never_rewrites_a_terminal_row() {
    // The `status = 'grabbed'` scoping is the guarantee: a retired torrent
    // keeps being re-offered, so a later re-walk must not overwrite the
    // first reason with its own.
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let created = repo.insert(&sample("rid-fail")).await.expect("insert");

    repo.fail_by_client_handle(created.download_client, "deadbeef", "first reason", 1_000)
        .await
        .expect("fail");
    let failed = repo
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("row present");
    assert_eq!(GrabStatus::Failed, failed.status);
    assert_eq!(Some("first reason".to_owned()), failed.failure_reason);

    repo.fail_by_client_handle(
        created.download_client,
        "deadbeef",
        "a later re-walk",
        1_000,
    )
    .await
    .expect("second fail is a no-op");
    let unchanged = repo
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("row present");
    assert_eq!(
        Some("first reason".to_owned()),
        unchanged.failure_reason,
        "a terminal row keeps the reason it was retired with",
    );
}

#[tokio::test]
async fn failing_a_grab_by_id_serves_a_row_with_no_client_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut handleless = sample("rid-handleless");
    handleless.external_id = None;
    let created = repo.insert(&handleless).await.expect("insert");

    repo.fail_by_id(created.id, "vanished", 1_000)
        .await
        .expect("fail by id");

    let failed = repo
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("row present");
    assert_eq!(GrabStatus::Failed, failed.status);
    assert_eq!(Some("vanished".to_owned()), failed.failure_reason);
}

#[tokio::test]
async fn mark_imported_by_client_handle_flips_every_open_grab_on_the_handle() {
    // Two duplicate grabs 14 minutes apart share one info-hash on the same
    // client (qBittorrent dedups them onto a single torrent). Flipping only the
    // latest stranded the older row open forever; both open rows on that
    // client must settle together.
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut first = sample("rid-old");
    first.external_id = Some("hash-shared".to_owned());
    first.grabbed_at = 100;
    let first = repo.insert(&first).await.expect("first");
    let mut second = sample("rid-new");
    second.external_id = Some("hash-shared".to_owned());
    second.grabbed_at = 200;
    let second = repo.insert(&second).await.expect("second");
    // A third grab on the same handle that already went terminal must stay put.
    let mut done = sample("rid-done");
    done.external_id = Some("hash-shared".to_owned());
    done.grabbed_at = 50;
    done.status = GrabStatus::Failed;
    let done = repo.insert(&done).await.expect("done");

    repo.mark_imported_by_client_handle(1, "hash-shared", None, 1_000)
        .await
        .expect("mark_imported_by_client_handle");
    assert_eq!(
        GrabStatus::Imported,
        repo.by_id(first.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "the older open grab is flipped too, not stranded",
    );
    assert_eq!(
        GrabStatus::Imported,
        repo.by_id(second.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "the newer open grab is flipped",
    );
    assert_eq!(
        GrabStatus::Failed,
        repo.by_id(done.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "an already-terminal grab on the handle is left untouched",
    );
}

#[tokio::test]
async fn a_handle_is_its_newest_open_grabs_and_the_newest_ones_once_none_is_open() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, movie) = ((GrabTargetKind::Album, 7), (GrabTargetKind::Movie, 7));
    for (kind, id) in [album, movie] {
        seed_title(&storage, GrabTarget { kind, id }).await;
    }
    let repo = storage.grab_history();
    let mut ids = Vec::new();
    for title in [album, movie] {
        let grab = targeted_grab_on(1, "h-shared", GrabStatus::Grabbed, title);
        ids.push(repo.insert(&grab).await.expect("insert grab").id);
    }
    let handles = ["h-shared".to_owned()];
    let whose = async || {
        (
            repo.by_client_handle(1, "h-shared")
                .await
                .expect("the grab reads")
                .map(|grab| grab.id),
            repo.media_targets_for(&handles)
                .await
                .expect("the target reads")
                .get("h-shared")
                .map(|target| target.kind),
            repo.take_timeout_retry(1, "h-shared", 500)
                .await
                .expect("the retry writes"),
        )
    };

    let mut read = vec![whose().await];
    for id in [ids[1], ids[0]] {
        repo.fail_by_id(id, "refused", 600).await.expect("it ends");
        read.push(whose().await);
    }

    assert_eq!(
        vec![
            (Some(ids[1]), Some(GrabTargetKind::Movie), true),
            (Some(ids[0]), Some(GrabTargetKind::Album), true),
            (Some(ids[1]), Some(GrabTargetKind::Movie), false),
        ],
        read,
    );
}

#[tokio::test]
async fn an_import_ends_its_titles_grabs_as_imported_and_another_titles_as_failed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for id in [7, 8] {
        let kind = GrabTargetKind::Album;
        seed_title(&storage, GrabTarget { kind, id }).await;
    }
    let repo = storage.grab_history();
    for title in [Some(8), Some(7), None, Some(7)] {
        let grab = NewGrab {
            media_target: title.map(|id| GrabTarget {
                kind: GrabTargetKind::Album,
                id,
            }),
            ..grab_on(1, "h-shared", GrabStatus::Grabbed, 100)
        };
        repo.insert(&grab).await.expect("insert grab");
    }

    let title = GrabTarget {
        kind: GrabTargetKind::Album,
        id: 7,
    };
    repo.mark_imported_by_client_handle(1, "h-shared", Some(title), 600)
        .await
        .expect("the grabs end");

    let ended: Vec<_> = repo
        .list()
        .await
        .expect("the grabs")
        .into_iter()
        .rev()
        .map(|grab| (grab.status, grab.failure_reason))
        .collect();
    let imported = (GrabStatus::Imported, None);
    assert_eq!(
        vec![
            (
                GrabStatus::Failed,
                Some("its download was imported for another title".to_owned()),
            ),
            imported.clone(),
            imported.clone(),
            imported,
        ],
        ended,
    );
}

#[tokio::test]
async fn client_handle_operations_never_cross_two_clients_sharing_one_hash() {
    // Two enabled clients of the same kind can each hold the same
    // info-hash for two *separate* physical downloads. The client-scoped
    // by-handle operations must attribute each solely to its own client — a
    // flip, a resolution, and a progress stamp for client 1's grab must leave
    // client 2's grab on the same handle completely untouched.
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut on_one = sample("rid-client-1");
    on_one.download_client = 1;
    on_one.external_id = Some("hash-shared".to_owned());
    let on_one = repo.insert(&on_one).await.expect("client-1 grab");
    let mut on_two = sample("rid-client-2");
    on_two.download_client = 2;
    on_two.external_id = Some("hash-shared".to_owned());
    let on_two = repo.insert(&on_two).await.expect("client-2 grab");

    // Resolution is client-scoped: each client resolves its own grab.
    assert_eq!(
        "rid-client-1",
        repo.by_client_handle(1, "hash-shared")
            .await
            .expect("by_client_handle")
            .expect("some")
            .release_id,
    );
    assert_eq!(
        "rid-client-2",
        repo.by_client_handle(2, "hash-shared")
            .await
            .expect("by_client_handle")
            .expect("some")
            .release_id,
    );

    // A progress stamp for client 1 touches only client 1's grab.
    repo.touch_progress(1, "hash-shared", 777)
        .await
        .expect("touch_progress");
    assert_eq!(
        Some(777),
        repo.by_id(on_one.id)
            .await
            .expect("by_id")
            .expect("some")
            .last_progress_at,
    );
    assert_eq!(
        None,
        repo.by_id(on_two.id)
            .await
            .expect("by_id")
            .expect("some")
            .last_progress_at,
        "client 2's grab is not progressed by client 1's poll",
    );

    // Settling client 1's grab leaves client 2's open and healthy.
    repo.mark_imported_by_client_handle(1, "hash-shared", None, 1_000)
        .await
        .expect("mark_imported_by_client_handle");
    assert_eq!(
        GrabStatus::Imported,
        repo.by_id(on_one.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
    );
    assert_eq!(
        GrabStatus::Grabbed,
        repo.by_id(on_two.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "client 2's grab stays open when client 1's is imported",
    );
}

#[tokio::test]
async fn has_open_grab_reflects_the_grab_lifecycle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: 5,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: 6,
        },
    )
    .await;
    let repo = storage.grab_history();
    assert!(
        !repo
            .has_open_grab(GrabTargetKind::Series, 5)
            .await
            .expect("has_open_grab"),
        "a target with no grab has no open grab",
    );
    let mut grab = sample("rid-open");
    grab.media_target = Some(GrabTarget {
        kind: GrabTargetKind::Series,
        id: 5,
    });
    let created = repo.insert(&grab).await.expect("insert");
    assert!(
        repo.has_open_grab(GrabTargetKind::Series, 5)
            .await
            .expect("has_open_grab"),
        "a grabbed row is an open grab",
    );
    // A different target is unaffected.
    assert!(
        !repo
            .has_open_grab(GrabTargetKind::Series, 6)
            .await
            .expect("has_open_grab"),
    );
    for terminal in [GrabStatus::Imported, GrabStatus::Failed] {
        repo.mark_status(created.id, terminal, 1_000)
            .await
            .expect("mark_status");
        assert!(
            !repo
                .has_open_grab(GrabTargetKind::Series, 5)
                .await
                .expect("has_open_grab"),
            "a {terminal:?} grab is no longer open",
        );
    }
}

#[tokio::test]
async fn an_open_grab_of_a_release_counts_only_for_its_own_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    for kind in [
        GrabTargetKind::Movie,
        GrabTargetKind::Series,
        GrabTargetKind::Album,
    ] {
        let title = GrabTarget { kind, id: 5 };
        let other_title = GrabTarget { kind, id: 6 };
        seed_title(&storage, title).await;
        seed_title(&storage, other_title).await;
        let mut grab = sample("rid-open");
        grab.media_target = Some(title);
        let created = repo.insert(&grab).await.expect("insert");
        let open = |target: GrabTarget, release_id: &'static str| {
            let repo = storage.grab_history();
            async move {
                repo.has_open_grab_of_release(target, release_id)
                    .await
                    .expect("has_open_grab_of_release")
            }
        };

        assert_eq!(
            [true, false, false],
            [
                open(title, "rid-open").await,
                open(other_title, "rid-open").await,
                open(title, "rid-other").await,
            ],
            "a {kind:?} grab is open for its own release and title, never another title's or \
                 another release's",
        );
        for terminal in [GrabStatus::Imported, GrabStatus::Failed] {
            repo.mark_status(created.id, terminal, 1_000)
                .await
                .expect("mark_status");
            assert!(
                !open(title, "rid-open").await,
                "a {terminal:?} {kind:?} grab is no longer open",
            );
        }
    }
}

#[tokio::test]
async fn open_grabs_returns_only_grabbed_rows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let mut open_older = sample("rid-open-old");
    open_older.grabbed_at = 100;
    let open_older = repo.insert(&open_older).await.expect("open older");
    let mut open_newer = sample("rid-open-new");
    open_newer.grabbed_at = 200;
    let open_newer = repo.insert(&open_newer).await.expect("open newer");
    let closed = repo.insert(&sample("rid-closed")).await.expect("closed");
    repo.mark_status(closed.id, GrabStatus::Imported, 1_000)
        .await
        .expect("mark_status");

    let open = repo.open_grabs().await.expect("open_grabs");
    assert_eq!(
        vec![open_newer.id, open_older.id],
        open.iter().map(|g| g.id).collect::<Vec<_>>(),
        "only the two grabbed rows, newest first",
    );
}

#[tokio::test]
async fn retired_handles_reads_the_newest_grab_on_each_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    for grab in [
        grab_on(1, "h-retired", GrabStatus::Failed, 100),
        grab_on(1, "h-regrabbed", GrabStatus::Failed, 100),
        grab_on(1, "h-regrabbed", GrabStatus::Grabbed, 200),
        grab_on(1, "h-imported-later", GrabStatus::Failed, 100),
        grab_on(1, "h-imported-later", GrabStatus::Imported, 200),
        grab_on(1, "h-open", GrabStatus::Grabbed, 100),
    ] {
        repo.insert(&grab).await.expect("insert grab");
    }

    let retired = repo
        .retired_handles(
            1,
            &[
                "h-retired",
                "h-regrabbed",
                "h-imported-later",
                "h-open",
                "h-never-grabbed",
            ],
        )
        .await
        .expect("retired_handles");

    assert_eq!(
        HashSet::from(["h-retired".to_owned()]),
        retired,
        "only a handle whose newest grab is `failed` reads retired",
    );
}

#[tokio::test]
async fn retired_video_handles_are_the_retired_handles_whose_newest_grab_names_a_movie_or_series() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for target in [
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
        GrabTarget {
            kind: GrabTargetKind::Series,
            id: 7,
        },
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    ] {
        seed_title(&storage, target).await;
    }
    let repo = storage.grab_history();
    for grab in [
        targeted_grab_on(1, "h-movie", GrabStatus::Failed, (GrabTargetKind::Movie, 7)),
        targeted_grab_on(
            1,
            "h-series",
            GrabStatus::Failed,
            (GrabTargetKind::Series, 7),
        ),
        targeted_grab_on(1, "h-album", GrabStatus::Failed, (GrabTargetKind::Album, 7)),
        targeted_grab_on(
            1,
            "h-imported",
            GrabStatus::Imported,
            (GrabTargetKind::Movie, 7),
        ),
        grab_on(1, "h-untargeted", GrabStatus::Failed, 100),
    ] {
        repo.insert(&grab).await.expect("insert grab");
    }

    let retired = repo
        .retired_video_handles(
            1,
            &[
                "h-movie",
                "h-series",
                "h-album",
                "h-imported",
                "h-untargeted",
            ],
        )
        .await
        .expect("retired_video_handles");

    assert_eq!(
        HashSet::from(["h-movie".to_owned(), "h-series".to_owned()]),
        retired,
        "an album's, an untargeted and an imported grab's handles are left out",
    );
}

#[tokio::test]
async fn a_download_imported_since_its_newest_grab_was_made_is_not_retired() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let pack = GrabTarget {
        kind: GrabTargetKind::Series,
        id: 7,
    };
    seed_title(&storage, pack).await;
    let repo = storage.grab_history();
    for (handle, imported_at) in [
        ("h-kept", 300),
        ("h-same-second", 200),
        ("h-earlier-life", 199),
    ] {
        for (grabbed_at, end, at) in [
            (100, GrabStatus::Imported, imported_at),
            (200, GrabStatus::Failed, 250),
        ] {
            let grab = repo
                .insert(&NewGrab {
                    media_target: Some(pack),
                    ..grab_on(1, handle, GrabStatus::Grabbed, grabbed_at)
                })
                .await
                .expect("the grab");
            repo.mark_status(grab.id, end, at).await.expect("its end");
        }
    }
    let handles = ["h-kept", "h-same-second", "h-earlier-life"];

    let retired = [
        repo.retired_video_handles(1, &handles).await,
        repo.retired_handles(1, &handles).await,
    ]
    .map(|read| read.expect("the retired handles"));

    assert_eq!(
        [(); 2].map(|()| HashSet::from(["h-earlier-life".to_owned()])),
        retired,
        "an import after the failed grab was made keeps the download; one before it, of an \
             earlier life of the same handle, does not",
    );
}

#[tokio::test]
async fn retired_handles_never_cross_two_clients_sharing_one_handle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    repo.insert(&grab_on(2, "h-shared", GrabStatus::Failed, 100))
        .await
        .expect("client-2 grab");
    repo.insert(&grab_on(1, "h-shared", GrabStatus::Grabbed, 50))
        .await
        .expect("client-1 grab");

    assert!(
        repo.retired_handles(1, &["h-shared"])
            .await
            .expect("client 1")
            .is_empty(),
        "client 2's retirement says nothing about client 1's open grab",
    );
    assert_eq!(
        HashSet::from(["h-shared".to_owned()]),
        repo.retired_handles(2, &["h-shared"])
            .await
            .expect("client 2"),
        "client 2's own retirement reads retired",
    );
}

#[tokio::test]
async fn retired_handles_of_no_handles_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let retired = storage
        .grab_history()
        .retired_handles(1, &[])
        .await
        .expect("retired_handles");
    assert!(retired.is_empty(), "no handles asked, none retired");
}

#[cfg(feature = "crypto")]
#[tokio::test]
async fn count_open_for_client_counts_only_that_clients_grabbed_rows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    for grab in [
        grab_on(1, "h-open-a", GrabStatus::Grabbed, 100),
        grab_on(1, "h-open-b", GrabStatus::Grabbed, 101),
        grab_on(1, "h-imported", GrabStatus::Imported, 102),
        grab_on(1, "h-failed", GrabStatus::Failed, 103),
        grab_on(2, "h-other-client", GrabStatus::Grabbed, 104),
    ] {
        repo.insert(&grab).await.expect("insert");
    }
    let mut conn = storage.pool().read().acquire().await.expect("connection");

    let counts = [
        super::count_open_for_client(&mut conn, 1)
            .await
            .expect("client 1"),
        super::count_open_for_client(&mut conn, 2)
            .await
            .expect("client 2"),
        super::count_open_for_client(&mut conn, 3)
            .await
            .expect("client 3"),
    ];

    assert_eq!(
        [2, 1, 0],
        counts,
        "terminal grabs and other clients' grabs are not counted",
    );
}

fn targeted_grab_on(
    download_client: i64,
    external_id: &str,
    status: GrabStatus,
    (kind, target_id): (GrabTargetKind, i64),
) -> NewGrab {
    NewGrab {
        media_target: Some(GrabTarget {
            kind,
            id: target_id,
        }),
        ..grab_on(download_client, external_id, status, 100)
    }
}

async fn judged(
    storage: &Storage,
    album_id: i64,
    matcher_version: i64,
) -> Vec<(String, String, bool)> {
    storage
        .grab_history()
        .judged_releases(album_id, MatcherVersion::new(matcher_version))
        .await
        .expect("judged releases")
        .into_iter()
        .map(|judged| {
            (
                judged.release_id,
                judged.external_id.unwrap_or_default(),
                judged.imported,
            )
        })
        .collect()
}

#[tokio::test]
async fn judged_releases_are_the_albums_grabs_a_matcher_this_new_or_newer_stamped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 8,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    let repo = storage.grab_history();
    let album = (GrabTargetKind::Album, 7);
    for (grab, stamp) in [
        (
            targeted_grab_on(1, "h-imported", GrabStatus::Imported, album),
            Some(2),
        ),
        (
            targeted_grab_on(1, "h-old", GrabStatus::Failed, album),
            Some(1),
        ),
        (
            targeted_grab_on(1, "h-unjudged", GrabStatus::Failed, album),
            None,
        ),
        (
            targeted_grab_on(
                1,
                "h-other-album",
                GrabStatus::Imported,
                (GrabTargetKind::Album, 8),
            ),
            Some(2),
        ),
        (
            targeted_grab_on(
                1,
                "h-movie",
                GrabStatus::Imported,
                (GrabTargetKind::Movie, 7),
            ),
            Some(2),
        ),
    ] {
        let external_id = grab.external_id.clone().expect("handle");
        let target_id = grab.media_target.expect("typed grab").id;
        repo.insert(&grab).await.expect("insert");
        if let Some(version) = stamp {
            repo.stamp_matcher_version(1, &external_id, target_id, MatcherVersion::new(version))
                .await
                .expect("stamp");
        }
    }

    assert_eq!(
        (
            vec![(
                "rid-h-imported-100".to_owned(),
                "h-imported".to_owned(),
                true
            )],
            vec![
                (
                    "rid-h-imported-100".to_owned(),
                    "h-imported".to_owned(),
                    true
                ),
                ("rid-h-old-100".to_owned(), "h-old".to_owned(), false),
            ],
        ),
        (judged(&storage, 7, 2).await, judged(&storage, 7, 1).await),
        "only album 7's grabs stamped by the asked matcher or a newer one are judged, each \
             saying whether it imported; another album's, a movie's and an unstamped grab never \
             are",
    );
}

#[tokio::test]
async fn a_matcher_stamp_skips_an_open_grab_another_album_and_another_clients_download() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 8,
        },
    )
    .await;
    let repo = storage.grab_history();
    let album = (GrabTargetKind::Album, 7);
    let mut open = targeted_grab_on(1, "h-shared", GrabStatus::Grabbed, album);
    open.release_id = "rid-open".to_owned();
    for grab in [
        targeted_grab_on(1, "h-shared", GrabStatus::Imported, album),
        open,
        targeted_grab_on(
            1,
            "h-shared",
            GrabStatus::Failed,
            (GrabTargetKind::Album, 8),
        ),
        targeted_grab_on(2, "h-shared", GrabStatus::Failed, album),
    ] {
        repo.insert(&grab).await.expect("insert");
    }

    repo.stamp_matcher_version(1, "h-shared", 7, MatcherVersion::new(3))
        .await
        .expect("stamp");

    assert_eq!(
        (
            vec![("rid-h-shared-100".to_owned(), "h-shared".to_owned(), true)],
            Vec::new(),
        ),
        (judged(&storage, 7, 3).await, judged(&storage, 8, 3).await),
        "album 7's terminal grab on client 1's handle is stamped; the open grab on it, \
             album 8's grab on the same download and client 2's grab on the same handle \
             are not",
    );
}

#[tokio::test]
async fn a_verdict_stamped_by_id_marks_that_terminal_grab_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let failed = repo
        .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 100))
        .await
        .expect("insert");
    let sibling = repo
        .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 200))
        .await
        .expect("insert");
    let open = repo
        .insert(&grab_on(1, "h-open", GrabStatus::Grabbed, 300))
        .await
        .expect("insert");

    for id in [failed.id, open.id, open.id + 1] {
        repo.stamp_matcher_version_of(id, MatcherVersion::new(3))
            .await
            .expect("stamp");
    }

    let mut stamped = Vec::new();
    for id in [failed.id, sibling.id, open.id] {
        stamped.push(
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT matcher_version FROM grab_history WHERE id = ?1",
            )
            .bind(id)
            .fetch_one(storage.pool().read())
            .await
            .expect("the stamp reads"),
        );
    }
    assert_eq!(
        vec![Some(3), None, None],
        stamped,
        "the terminal grab named is stamped; its sibling on the handle, an open grab \
             and an absent id are left as they are",
    );
}

const DAY: i64 = 86_400;

const fn title(kind: GrabTargetKind, id: i64) -> GrabTarget {
    GrabTarget { kind, id }
}

async fn open_grab(storage: &Storage, target: GrabTarget, episodes: &[i64]) -> GrabRecord {
    let handle = format!(
        "handle-{}",
        storage.grab_history().list().await.unwrap().len()
    );
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle),
            media_target: Some(target),
            ..sample("rid-dead")
        })
        .await
        .expect("insert");
    for episode in episodes {
        sqlx::query(
            "INSERT INTO episode_history (episode_id, kind, release_title, grab_id, created_at)
                 VALUES (?1, 'grabbed', 'Dead', ?2, 1)",
        )
        .bind(episode)
        .bind(grab.id)
        .execute(storage.pool().write())
        .await
        .expect("the coverage writes");
    }
    grab
}

async fn dead_post(storage: &Storage, target: GrabTarget, episodes: &[i64], ended: i64) {
    let grab = open_grab(storage, target, episodes).await;
    storage
        .grab_history()
        .fail_asking_for_a_retry(1, grab.external_id.as_deref().unwrap(), "Aborted", ended)
        .await
        .expect("the dead post retires its grab");
}

async fn seed_two_episodes(storage: &Storage) {
    seed_title(storage, title(GrabTargetKind::Series, 6)).await;
    for statement in [
        "INSERT INTO seasons (id, series_id, number, monitored) VALUES (60, 6, 1, 1)",
        "INSERT INTO episodes (id, series_id, season_id, number, monitored)
             VALUES (601, 6, 60, 1, 1), (602, 6, 60, 2, 1)",
    ] {
        sqlx::query(statement)
            .execute(storage.pool().write())
            .await
            .expect("the episodes are seeded");
    }
}

async fn owed(storage: &Storage, scope: RetryScope, now: i64) -> HashSet<i64> {
    storage
        .grab_history()
        .retries_owed(scope, at(now))
        .await
        .expect("the owed retries read")
}

#[tokio::test]
async fn a_movie_is_owed_a_retry_until_its_next_search_and_only_by_a_grab_that_asked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = title(GrabTargetKind::Movie, 7);
    seed_title(&storage, movie).await;
    let scope = RetryScope::Movie(7);
    let stalled = open_grab(&storage, movie, &[]).await;
    storage
        .grab_history()
        .fail_by_client_handle(1, stalled.external_id.as_deref().unwrap(), "stalled", DAY)
        .await
        .expect("a stall asks for nothing");
    let after_a_stall = owed(&storage, scope, DAY + 60).await;
    dead_post(&storage, movie, &[], DAY).await;
    storage
        .movies()
        .mark_searched(7, at(DAY))
        .await
        .expect("the search that grabbed the dead post stamps its second");

    let after_the_dead_post = owed(&storage, scope, DAY + 60).await;
    let a_day_on = owed(&storage, scope, 2 * DAY).await;
    storage
        .movies()
        .mark_searched(7, at(DAY + 120))
        .await
        .expect("the next search stamps the movie");

    assert_eq!(
        [
            HashSet::new(),
            HashSet::from([7]),
            HashSet::new(),
            HashSet::new(),
        ],
        [
            after_a_stall,
            after_the_dead_post,
            a_day_on,
            owed(&storage, scope, DAY + 180).await,
        ],
    );
}

#[tokio::test]
async fn a_dead_post_its_operator_imported_by_hand_asks_for_nothing_more() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = title(GrabTargetKind::Album, 5);
    seed_title(&storage, album).await;
    let artist: i64 = sqlx::query_scalar("SELECT artist_id FROM albums WHERE id = 5")
        .fetch_one(storage.pool().read())
        .await
        .expect("the album's artist");
    dead_post(&storage, album, &[], DAY).await;
    let before = owed(&storage, RetryScope::Artist(artist), DAY + 60).await;
    let grab = storage
        .grab_history()
        .list()
        .await
        .expect("grabs")
        .remove(0);

    storage
        .grab_history()
        .mark_imported_by_hand(grab.id, DAY + 30)
        .await
        .expect("the hand import settles the grab");

    assert_eq!(
        (HashSet::from([5]), HashSet::new()),
        (
            before,
            owed(&storage, RetryScope::Artist(artist), DAY + 60).await
        ),
    );
}

#[tokio::test]
async fn only_the_episodes_a_dead_post_covered_are_owed_a_retry() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_two_episodes(&storage).await;
    dead_post(&storage, title(GrabTargetKind::Series, 6), &[602], DAY).await;

    assert_eq!(
        (HashSet::from([602]), HashSet::new()),
        (
            owed(&storage, RetryScope::Series(6), DAY + 60).await,
            owed(&storage, RetryScope::Series(7), DAY + 60).await,
        ),
    );
}

#[tokio::test]
async fn the_retries_taken_are_the_days_highest_count_over_the_titles_a_grab_covers() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_two_episodes(&storage).await;
    let series = title(GrabTargetKind::Series, 6);
    let movie = title(GrabTargetKind::Movie, 7);
    let album = title(GrabTargetKind::Album, 5);
    for target in [movie, album] {
        seed_title(&storage, target).await;
    }
    dead_post(&storage, series, &[601], 1).await;
    dead_post(&storage, series, &[601], DAY).await;
    dead_post(&storage, series, &[601, 602], DAY + 10).await;
    dead_post(&storage, movie, &[], DAY).await;
    sqlx::query("INSERT INTO tracks (id, album_id, disc_number, track_number, title) VALUES (50, 5, 1, 1, 'Song')")
        .execute(storage.pool().write())
        .await
        .expect("the track is seeded");
    let item = open_grab(&storage, album, &[]).await;
    sqlx::query("INSERT INTO grab_tracks (grab_id, track_id, file) VALUES (?1, 50, '01.flac')")
        .bind(item.id)
        .execute(storage.pool().write())
        .await
        .expect("the item grab's coverage writes");
    let untargeted = storage
        .grab_history()
        .insert(&sample("rid-untargeted"))
        .await
        .expect("insert");
    let mut taken = Vec::new();

    for grab in [
        open_grab(&storage, series, &[601, 602]).await,
        open_grab(&storage, series, &[602]).await,
        open_grab(&storage, series, &[]).await,
        open_grab(&storage, movie, &[]).await,
        open_grab(&storage, album, &[]).await,
        item,
        untargeted,
    ] {
        taken.push(
            storage
                .grab_history()
                .retries_taken(&grab, at(DAY + 60))
                .await
                .expect("the retries taken read"),
        );
    }

    assert_eq!(
        vec![Some(2), Some(1), None, Some(1), Some(0), None, None],
        taken,
        "a pack of both episodes, one episode, a pack that recorded none, the movie, \
             the album, one track of it and a grab made for no title",
    );
}

fn grab_on(
    download_client: i64,
    external_id: &str,
    status: GrabStatus,
    grabbed_at: i64,
) -> NewGrab {
    NewGrab {
        download_client,
        external_id: Some(external_id.to_owned()),
        status,
        grabbed_at,
        ..sample(&format!("rid-{external_id}-{grabbed_at}"))
    }
}
