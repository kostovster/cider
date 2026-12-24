use cider_core::{EpisodeHistoryKind, FailureReason, GrabStatus, GrabTargetKind};
use cider_search::{AdapterCache, ErrorCause, QueueItemView, QueueStateView, SearchService};
use cider_storage::test_util::{self, TestStorage, storage};
use cider_storage::{
    ClientReportedError, GrabTarget, NewBlocklistEntry, NewEpisodeHistory, NewGrab, Storage,
};
use jiff::{SignedDuration, Timestamp};

use super::super::{
    ChildHistory, FailReason, Sighting, UnusableContent, Verdict, classify, client_index,
    reconcile_open_grabs, retire_in_storage,
};
use super::{
    NOW, REMOVAL_GRACE_SECS, STARTED_LONG_AGO, config, failure_reason_of, long_running,
    missing_since_grabbed, queue_item, seed_movie, seed_series, tick,
};

// One pass over the open grabs as stored, now, against no client, each grab
// read missing since it was grabbed.
async fn pass_now(storage: &Storage, items: &[QueueItemView]) {
    let search = SearchService::new(storage, AdapterCache::default());
    let grabs = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs");
    reconcile_open_grabs(
        storage,
        &search,
        items,
        &grabs,
        &client_index(&[]),
        &config(),
        long_running(Timestamp::now(), &missing_since_grabbed(&grabs)),
    )
    .await;
}

#[tokio::test]
async fn a_vanished_retirement_records_why_on_the_grab() {
    // A vanished retirement deliberately writes no blocklist row.
    let TestStorage { storage, dir: _dir } = storage().await;
    let record = storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("rutracker".to_owned()),
            external_id: Some("hash-vanished-trace".to_owned()),
            ..test_util::new_grab(
                "rid-vanished-trace",
                "Gone.Torrent.2024",
                NOW - REMOVAL_GRACE_SECS - 1,
            )
        })
        .await
        .expect("insert grab");

    retire_in_storage(
        &storage,
        &record,
        &FailReason::Removed,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    assert!(
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .is_empty(),
        "a vanished release stays acquirable",
    );
    assert_eq!(
        Some(FailureReason::Vanished.to_string()),
        failure_reason_of(&storage, "hash-vanished-trace").await,
        "but the grab records why it was retired",
    );
}

#[tokio::test]
async fn a_stalled_release_is_blocklisted_for_fourteen_days_and_an_operators_delete_for_good() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let now = Timestamp::now();
    for (release_id, days_ago) in [("rid-stalled-long-ago", 15), ("rid-stalled-lately", 13)] {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(format!("hash-{release_id}")),
                ..test_util::new_grab(
                    release_id,
                    "Dead.Swarm.2024",
                    (now - SignedDuration::from_hours(24 * (days_ago + 1))).as_second(),
                )
            })
            .await
            .expect("insert grab");
        retire_in_storage(
            &storage,
            &grab,
            &FailReason::Stalled,
            ChildHistory::Failed,
            now - SignedDuration::from_hours(24 * days_ago),
        )
        .await
        .expect("retire");
    }
    storage
        .blocklist()
        .insert(&NewBlocklistEntry {
            release_id: "rid-deleted-by-operator".to_owned(),
            title: None,
            target: None,
            reason: "deleted by operator".to_owned(),
            indexer: None,
            blocklisted_at: (now - SignedDuration::from_hours(24 * 15)).as_second(),
        })
        .await
        .expect("the operator's entry lands");

    tick(&storage, NOW).await;

    let kept = storage
        .blocklist()
        .release_ids()
        .await
        .expect("release_ids");
    assert_eq!(
        [false, true, true],
        [
            "rid-stalled-long-ago",
            "rid-stalled-lately",
            "rid-deleted-by-operator"
        ]
        .map(|release_id| kept.contains(release_id)),
        "only the stall older than fourteen days is dropped",
    );
}

#[tokio::test]
async fn a_grab_with_no_client_handle_still_leaves_a_trace() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let record = storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("mixtapetorrent".to_owned()),
            ..test_util::new_grab(
                "rid-no-handle",
                "Handleless.Release.2024",
                NOW - REMOVAL_GRACE_SECS - 1,
            )
        })
        .await
        .expect("insert grab");

    retire_in_storage(
        &storage,
        &record,
        &FailReason::Stalled,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    assert!(
        storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .is_empty(),
        "the handleless grab is retired, not left open forever",
    );
    let listed = storage.blocklist().list().await.expect("blocklist");
    assert_eq!(1, listed.len(), "a stalled retirement blocklists");
    assert_eq!(
        Some("mixtapetorrent".to_owned()),
        listed[0].indexer,
        "and the entry names the indexer that produced it",
    );
    let reloaded = storage
        .grab_history()
        .by_id(record.id)
        .await
        .expect("grab lookup")
        .expect("grab row");
    assert_eq!(
        Some(FailureReason::Stalled.to_string()),
        reloaded.failure_reason
    );
}

#[tokio::test]
async fn the_client_error_text_survives_onto_the_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let record = storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("rutracker".to_owned()),
            external_id: Some("hash-errored".to_owned()),
            ..test_util::new_grab("rid-errored", "Broken.Release.2024", NOW)
        })
        .await
        .expect("insert grab");

    let reason = FailReason::Errored(ClientReportedError::new(
        "torrent not registered with this tracker",
    ));
    retire_in_storage(
        &storage,
        &record,
        &reason,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    let recorded = failure_reason_of(&storage, "hash-errored")
        .await
        .expect("a reason is recorded");
    assert!(
        recorded.contains("torrent not registered with this tracker"),
        "the tracker's own words survive: {recorded}",
    );
}

#[tokio::test]
async fn vanished_grab_retires_and_flips_status_but_does_not_blocklist() {
    // A vanished (Removed) download was deleted OUTSIDE cider
    // (operator/cron cleanup), so the release was often good and must stay
    // acquirable — the retire flips the status but must NOT blocklist.
    let TestStorage { storage, dir: _dir } = storage().await;
    let new_grab = NewGrab {
        external_id: Some("hash-vanished".to_owned()),
        ..test_util::new_grab(
            "rid-vanished",
            "Gone.Torrent.2024",
            NOW - REMOVAL_GRACE_SECS - 1,
        )
    };
    let record = storage
        .grab_history()
        .insert(&new_grab)
        .await
        .expect("insert grab");

    let verdict = classify(
        &record,
        Sighting::MissingSince(record.grabbed_at),
        NOW,
        STARTED_LONG_AGO,
        None,
        &config(),
    );
    assert_eq!(Verdict::Fail(FailReason::Removed), verdict);
    let Verdict::Fail(reason) = verdict else {
        panic!("expected a failure verdict");
    };

    retire_in_storage(
        &storage,
        &record,
        &reason,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    assert!(
        storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .is_empty(),
        "the retired grab must no longer be open",
    );
    // But the release is NOT blocklisted — it may have been a good release the
    // external cleanup deleted, so it stays re-acquirable.
    assert!(
        !storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains("rid-vanished"),
        "a vanished release must NOT be blocklisted",
    );
}

#[tokio::test]
async fn stalled_grab_is_blocklisted_on_retire() {
    // A stalled/errored retire IS a release-quality
    // signal and still blocklists.
    let TestStorage { storage, dir: _dir } = storage().await;
    let record = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-stalled".to_owned()),
            ..test_util::new_grab("rid-stalled", "Dead.Swarm.2024", NOW)
        })
        .await
        .expect("insert grab");
    retire_in_storage(
        &storage,
        &record,
        &FailReason::Stalled,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");
    assert!(
        storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains("rid-stalled"),
        "a stalled release stays blocklisted (a real release-quality signal)",
    );
}

#[tokio::test]
async fn vanished_series_grab_still_records_child_failures_without_blocklisting() {
    // A vanished retire skips the blocklist but
    // STILL writes the per-child Failed history so the backoff counts it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episode_id) = seed_series(&storage, 7).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-vs".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            ..test_util::new_grab(
                "rid-vanished-series",
                "Show.S01.1080p",
                NOW - REMOVAL_GRACE_SECS - 1,
            )
        })
        .await
        .expect("grab");
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: Timestamp::from_second(200).expect("ts"),
        })
        .await
        .expect("grabbed row");

    retire_in_storage(
        &storage,
        &grab,
        &FailReason::Removed,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    assert!(
        !storage
            .blocklist()
            .release_ids()
            .await
            .expect("release_ids")
            .contains("rid-vanished-series"),
        "vanished: not blocklisted",
    );
    let failed = storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history")
        .into_iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Failed)
        .count();
    assert_eq!(
        1, failed,
        "the covered episode still gets a Failed row for the backoff"
    );
}

#[tokio::test]
async fn retiring_the_same_series_grab_twice_writes_one_child_failure() {
    // A still-seeding retired grab keeps reappearing as a completed
    // download, so retirement runs again over the same grab and the same
    // covered episodes. The per-child write is idempotent: an unchanged retirement adds
    // nothing.
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episode_id) = seed_series(&storage, 11).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-reretire".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            ..test_util::new_grab("rid-reretire", "Show.S01.1080p", NOW)
        })
        .await
        .expect("grab");
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: Timestamp::from_second(200).expect("ts"),
        })
        .await
        .expect("grabbed row");

    let first = Timestamp::from_second(300).expect("ts");
    let second = Timestamp::from_second(900).expect("ts");
    retire_in_storage(
        &storage,
        &grab,
        &FailReason::Unusable(UnusableContent::NoWantedEpisode),
        ChildHistory::Failed,
        first,
    )
    .await
    .expect("first retire");
    retire_in_storage(
        &storage,
        &grab,
        &FailReason::Unusable(UnusableContent::NoWantedEpisode),
        ChildHistory::Failed,
        second,
    )
    .await
    .expect("second retire");

    let failures: Vec<_> = storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("history")
        .into_iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Failed)
        .collect();
    assert_eq!(
        1,
        failures.len(),
        "a repeated retirement of the same grab adds no second Failed row",
    );
    assert_eq!(
        first, failures[0].created_at,
        "the surviving row keeps its original timestamp, so the damper's streak \
             clock is not refreshed by the re-walk",
    );
}

#[tokio::test]
async fn an_errored_retirement_redacts_the_client_text_everywhere_it_lands() {
    // The client's error reaches three columns, not one: the grab's
    // `failure_reason`, the blocklist entry's `reason`, and the per-child
    // `Failed` history detail. A private tracker quotes its announce URL back
    // on a refusal, so an unredacted copy in any of them persists a passkey.
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            indexer: Some("rutracker".to_owned()),
            external_id: Some("hash-passkey".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab("rid-passkey", "The.Matrix.1999.1080p", NOW)
        })
        .await
        .expect("grab");

    // Three shapes in one message: the passkey in a query, the same secret
    // in a PATH segment (which the display-form redactor deliberately keeps),
    // and in userinfo. All three must be gone from all three columns.
    let reason = FailReason::Errored(ClientReportedError::new(
        "tracker error: https://t.example/announce?passkey=s3cr3t&uid=9              https://t.example/s3cr3t/announce https://user:s3cr3t@t.example/a (403)",
    ));
    retire_in_storage(
        &storage,
        &grab,
        &reason,
        ChildHistory::Failed,
        Timestamp::now(),
    )
    .await
    .expect("retire");

    let stored_reason = failure_reason_of(&storage, "hash-passkey")
        .await
        .expect("a reason is recorded");
    let blocklisted = storage.blocklist().list().await.expect("blocklist");
    let detail = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history")
        .into_iter()
        .find(|row| row.event == cider_core::MovieHistoryKind::Failed)
        .and_then(|row| row.detail)
        .expect("a child failure is recorded");

    assert_eq!(1, blocklisted.len(), "an errored retirement blocklists");
    for landed in [
        stored_reason.as_str(),
        blocklisted[0].reason.as_str(),
        detail.as_str(),
    ] {
        assert!(
            !landed.contains("s3cr3t"),
            "the passkey must not be persisted: {landed}"
        );
        assert!(
            landed.contains("https://t.example/<redacted>"),
            "the tracker host survives, its path and query do not: {landed}"
        );
        assert!(
            landed.contains("https://<redacted>@t.example/<redacted>"),
            "userinfo is dropped too: {landed}"
        );
        assert!(
            landed.contains("403"),
            "the diagnosis around it survives: {landed}"
        );
    }
}

#[tokio::test]
async fn a_replayed_retirement_dedups_through_the_storage_sanitiser() {
    // The dedup compares against the STORED column, which the repos fold on
    // write. Both inputs here make that fold non-trivial: a client error long
    // enough to trip the length cap, and a release title carrying a
    // whitespace run the fold collapses. Comparing the composed-but-unfolded
    // text would read "not recorded" on every replay and append a duplicate
    // `Failed` per child forever.
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let (series_id, episode_id) = seed_series(&storage, 21).await;
    let long_error = format!("tracker said: {}", "why ".repeat(400));

    for (target, target_id, external_id) in [
        (GrabTargetKind::Movie, movie_id, "hash-fold-movie"),
        (GrabTargetKind::Series, series_id, "hash-fold-series"),
    ] {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(external_id.to_owned()),
                media_target: Some(GrabTarget {
                    kind: target,
                    id: target_id,
                }),
                ..test_util::new_grab(
                    &format!("rid-fold-{external_id}"),
                    "The   Matrix    1999  1080p",
                    NOW,
                )
            })
            .await
            .expect("grab");
        if matches!(target, GrabTargetKind::Series) {
            storage
                .episode_history()
                .record(&NewEpisodeHistory {
                    episode_id,
                    kind: EpisodeHistoryKind::Grabbed,
                    release_title: Some("The   Matrix    1999  1080p".to_owned()),
                    quality: None,
                    error: None,
                    grab_id: Some(grab.id),
                    created_at: Timestamp::from_second(NOW).expect("ts"),
                })
                .await
                .expect("grabbed row");
        }
        let reason = FailReason::Errored(ClientReportedError::new(&long_error));
        // Both retirements land AFTER the seeded `Grabbed` row, so the
        // second one's newest row is the `Failed` row the first one wrote —
        // the row the dedup is supposed to recognise.
        for secs in [NOW + 300, NOW + 900] {
            retire_in_storage(
                &storage,
                &grab,
                &reason,
                ChildHistory::Failed,
                Timestamp::from_second(secs).expect("ts"),
            )
            .await
            .expect("retire");
        }
    }

    let movie_failures = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("movie history")
        .into_iter()
        .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
        .count();
    assert_eq!(1, movie_failures, "the movie arm dedups a replay");

    let episode_failures = storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("episode history")
        .into_iter()
        .filter(|row| matches!(row.kind, EpisodeHistoryKind::Failed))
        .count();
    assert_eq!(1, episode_failures, "the episode arm dedups a replay");
}

#[tokio::test]
async fn a_replay_dedups_when_the_cap_falls_on_a_quoted_url() {
    // The sharpest shape of the same bug: the retirement label's 35-char
    // prefix shifts the client's quoted announce URL onto the cap boundary.
    // A character cut there leaves the truncation marker glued to a
    // URL-shaped token, which the repo's own fold re-reads as a URL and
    // rewrites — so the stored column and the composed comparison value
    // differ and every replay writes another `Failed` row.
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series_id, episode_id) = seed_series(&storage, 22).await;
    // 429 places the URL token's last character exactly on the cut.
    let client_error = format!(
        "{} https://tracker.example/aaaaaaaa/announce?passkey=s3cr3t tail",
        "y".repeat(429)
    );
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-cap-url".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: series_id,
            }),
            ..test_util::new_grab("rid-cap-url", "Show.S01.1080p", NOW)
        })
        .await
        .expect("grab");
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: Some("Show.S01.1080p".to_owned()),
            quality: None,
            error: None,
            grab_id: Some(grab.id),
            created_at: Timestamp::from_second(NOW).expect("ts"),
        })
        .await
        .expect("grabbed row");

    let reason = FailReason::Errored(ClientReportedError::new(&client_error));
    for secs in [NOW + 300, NOW + 900] {
        retire_in_storage(
            &storage,
            &grab,
            &reason,
            ChildHistory::Failed,
            Timestamp::from_second(secs).expect("ts"),
        )
        .await
        .expect("retire");
    }

    let rows: Vec<_> = storage
        .episode_history()
        .by_episode(episode_id)
        .await
        .expect("episode history")
        .into_iter()
        .filter(|row| matches!(row.kind, EpisodeHistoryKind::Failed))
        .collect();
    assert_eq!(1, rows.len(), "a replay adds no second row");
    let stored = rows[0].error.as_deref().unwrap_or_default();
    assert!(
        !stored.contains("s3cr3t"),
        "and the passkey is still gone: {stored}"
    );
}

#[tokio::test]
async fn retiring_a_movie_grab_twice_writes_one_child_failure() {
    // The same idempotency on the movie arm: its loop shares `loop_claim` and
    // this retirement seam, so it could spray the identical duplicate trail.
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-movie-reretire".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab("rid-movie-reretire", "The.Matrix.1999.1080p", NOW)
        })
        .await
        .expect("grab");

    for secs in [300, 900] {
        retire_in_storage(
            &storage,
            &grab,
            &FailReason::Unusable(UnusableContent::NoWantedEpisode),
            ChildHistory::Failed,
            Timestamp::from_second(secs).expect("ts"),
        )
        .await
        .expect("retire");
    }

    let failures = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history")
        .into_iter()
        .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
        .count();
    assert_eq!(
        1, failures,
        "a repeated retirement of the same grab adds no second Failed row",
    );
}

#[tokio::test]
async fn two_movie_grabs_retired_together_each_write_their_own_failure() {
    // The dedup must be per (child, grab), not per (child, reason): a movie can
    // carry two open grabs at once, and both
    // retiring in one tick are two real misses. Collapsing them would under-count
    // the backoff, which damps on the failure streak's length.
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let mut grabs = Vec::new();
    for release in ["The.Matrix.1999.1080p", "The.Matrix.1999.2160p"] {
        grabs.push(
            storage
                .grab_history()
                .insert(&NewGrab {
                    external_id: Some(format!("hash-{release}")),
                    media_target: Some(GrabTarget {
                        kind: GrabTargetKind::Movie,
                        id: movie_id,
                    }),
                    ..test_util::new_grab(&format!("rid-{release}"), release, NOW)
                })
                .await
                .expect("grab"),
        );
    }

    let now = Timestamp::from_second(300).expect("ts");
    for grab in &grabs {
        retire_in_storage(
            &storage,
            grab,
            &FailReason::Stalled,
            ChildHistory::Failed,
            now,
        )
        .await
        .expect("retire");
    }

    let failures = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history")
        .into_iter()
        .filter(|row| row.event == cider_core::MovieHistoryKind::Failed)
        .count();
    assert_eq!(
        2, failures,
        "two distinct grabs failing the same movie are two misses, not one",
    );
}

#[tokio::test]
async fn two_open_grabs_sharing_one_handle_both_retire_when_absent() {
    // qBittorrent dedups a re-grab onto one info-hash, leaving two open grabs
    // on the same handle. When it vanishes, BOTH must retire — the older
    // one must not be stranded open forever.
    let TestStorage { storage, dir: _dir } = storage().await;
    let insert = |release_id: &str, grabbed_at: i64| {
        let storage = &storage;
        let release_id = release_id.to_owned();
        async move {
            storage
                .grab_history()
                .insert(&NewGrab {
                    external_id: Some("hash-dup".to_owned()),
                    ..test_util::new_grab(&release_id, "Dup.Torrent.2024", grabbed_at)
                })
                .await
                .expect("insert grab")
        }
    };
    let older = insert("rid-older", NOW - REMOVAL_GRACE_SECS - 100).await;
    let newer = insert("rid-newer", NOW - REMOVAL_GRACE_SECS - 1).await;

    // open_grabs orders newest-first, matching the loop's real input.
    pass_now(&storage, &[]).await;

    assert!(
        storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs")
            .is_empty(),
        "both duplicate grabs on the shared handle retire; none stranded open",
    );
    assert_eq!(
        GrabStatus::Failed,
        storage
            .grab_history()
            .by_id(older.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
    );
    assert_eq!(
        GrabStatus::Failed,
        storage
            .grab_history()
            .by_id(newer.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
    );
}

#[tokio::test]
async fn two_clients_sharing_one_hash_are_judged_and_retired_independently() {
    // Two enabled clients of the same kind each hold the same info-hash
    // for a separate physical download. The reconciler must judge each grab
    // against ITS OWN client's queue item — an errored download on client 1 is
    // retired while a byte-complete one on client 2 is left, and retiring
    // client 1's grab must not cross-flip or blocklist client 2's.
    // (Errored/Completed are clock-independent, unlike the
    // stall path.)
    let TestStorage { storage, dir: _dir } = storage().await;
    let errored = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-dup".to_owned()),
            ..test_util::new_grab("rid-errored", "Dead.On.One.2024", NOW)
        })
        .await
        .expect("client-1 grab");
    let healthy = storage
        .grab_history()
        .insert(&NewGrab {
            download_client: 2,
            external_id: Some("hash-dup".to_owned()),
            ..test_util::new_grab("rid-healthy", "Alive.On.Two.2024", NOW)
        })
        .await
        .expect("client-2 grab");

    // The same info-hash sits in both clients' queues: errored on client 1,
    // byte-complete (import's to own) on client 2.
    let on_one = QueueItemView {
        client_id: 1,
        id: "hash-dup".to_owned(),
        ..queue_item(
            QueueStateView::Errored {
                reason: "disk full".to_owned(),
                cause: ErrorCause::Unspecified,
            },
            0.4,
        )
    };
    let on_two = QueueItemView {
        client_id: 2,
        id: "hash-dup".to_owned(),
        ..queue_item(QueueStateView::Completed, 1.0)
    };

    pass_now(&storage, &[on_one, on_two]).await;

    assert_eq!(
        GrabStatus::Failed,
        storage
            .grab_history()
            .by_id(errored.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "the errored grab on client 1 is retired",
    );
    assert_eq!(
        GrabStatus::Grabbed,
        storage
            .grab_history()
            .by_id(healthy.id)
            .await
            .expect("by_id")
            .expect("some")
            .status,
        "the healthy grab on client 2 is judged against its own queue item and left open",
    );
    let blocklisted = storage
        .blocklist()
        .release_ids()
        .await
        .expect("release_ids");
    assert!(
        blocklisted.contains("rid-errored"),
        "the errored release is blocklisted",
    );
    assert!(
        !blocklisted.contains("rid-healthy"),
        "client 2's healthy release is not blocklisted by client 1's retirement",
    );
}
