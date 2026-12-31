use cider_core::GrabTargetKind;

use crate::config::DB_FILE_NAME;
use crate::error::StorageError;
use crate::repo::GrabTarget;
use crate::storage::Storage;
use crate::test_util::{self, TestStorage, storage};

use super::{
    NewScanReviewItem, ParsedGuess, ReviewMedia, ReviewRefusal, ReviewStatus, ScanEnd, ScanPhase,
    ScanProgress,
};

fn show_guess() -> ParsedGuess {
    ParsedGuess::Episode {
        series_title: "Show".to_owned(),
        season: 1,
        episode: 1,
        episode_title: None,
    }
}

fn no_match_unit(path: &str) -> NewScanReviewItem {
    NewScanReviewItem {
        media_type: ReviewMedia::Series,
        path: path.to_owned(),
        parsed_guess: Some(show_guess()),
        candidates: "[]".to_owned(),
        created_at: 1,
    }
}

#[tokio::test]
async fn fresh_scan_run_is_idle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let run = storage.scan_run().get().await.expect("get");
    assert_eq!(
        ScanPhase::Idle,
        run.state,
        "a fresh install has never scanned"
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stored_state_no_scan_phase_names_fails_the_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query("UPDATE scan_run SET state = 'paused' WHERE id = 1")
        .execute(storage.pool().write())
        .await
        .expect("store a state the CHECK allows and nothing writes");
    let read = storage.scan_run().get().await;
    assert!(
        matches!(read, Err(StorageError::MalformedData(_))),
        "a paused run is no ScanPhase, got {read:?}"
    );
    storage.close().await;
}

#[tokio::test]
async fn try_start_wins_on_a_fresh_run() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let won = storage.scan_run().try_start(1_000).await.expect("start");
    assert!(won, "the first start wins the single-flight guard");
    storage.close().await;
}

#[tokio::test]
async fn try_start_transitions_state_to_running() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage.scan_run().try_start(1_000).await.expect("start");
    let run = storage.scan_run().get().await.expect("get");
    assert_eq!(
        ScanPhase::Running,
        run.state,
        "winning the guard marks the run running"
    );
    storage.close().await;
}

#[tokio::test]
async fn try_start_refuses_a_second_concurrent_scan() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage.scan_run().try_start(1_000).await.expect("first");
    let second = storage.scan_run().try_start(2_000).await.expect("second");
    assert!(
        !second,
        "a second start loses the guard while one is running"
    );
    storage.close().await;
}

#[tokio::test]
async fn finish_rearms_the_single_flight_guard() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage.scan_run().try_start(1_000).await.expect("start");
    storage
        .scan_run()
        .finish(ScanEnd::Completed, 2_000, None)
        .await
        .expect("finish");
    let restart = storage.scan_run().try_start(3_000).await.expect("restart");
    assert!(restart, "a completed run can be started again");
    storage.close().await;
}

#[tokio::test]
async fn a_stored_cancelled_run_reads_and_starts_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query("UPDATE scan_run SET state = 'cancelled' WHERE id = 1")
        .execute(storage.pool().write())
        .await
        .expect("store a cancelled run");
    let run = storage.scan_run().get().await.expect("get");
    assert_eq!(
        ScanPhase::Cancelled,
        run.state,
        "a stored cancelled run still reads"
    );
    let restart = storage.scan_run().try_start(3_000).await.expect("restart");
    assert!(restart, "a cancelled run can be started again");
    storage.close().await;
}

#[tokio::test]
async fn save_cursor_round_trips_the_resume_stamp() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage.scan_run().try_start(1_000).await.expect("start");
    storage
        .scan_run()
        .save_cursor(r#"{"root_folder_id":2,"unit_offset":7}"#, 1_100)
        .await
        .expect("save cursor");
    let run = storage.scan_run().get().await.expect("get");
    assert_eq!(
        Some(r#"{"root_folder_id":2,"unit_offset":7}"#.to_owned()),
        run.cursor,
        "the durable resume cursor survives a re-read",
    );
    storage.close().await;
}

#[tokio::test]
async fn add_progress_accumulates_the_run_counters() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage.scan_run().try_start(1_000).await.expect("start");
    storage
        .scan_run()
        .add_progress(
            ScanProgress {
                total_seen: 3,
                confident: 2,
                needs_review: 1,
                no_match: 0,
            },
            1_100,
        )
        .await
        .expect("first tick");
    storage
        .scan_run()
        .add_progress(
            ScanProgress {
                total_seen: 2,
                confident: 0,
                needs_review: 1,
                no_match: 1,
            },
            1_200,
        )
        .await
        .expect("second tick");
    let run = storage.scan_run().get().await.expect("get");
    assert_eq!(5, run.total_seen, "counters accumulate across ticks");
    storage.close().await;
}

#[tokio::test]
async fn what_a_run_tidied_up_and_named_outlasts_a_restart_and_a_new_run_starts_at_none() {
    let TestStorage { storage, dir } = storage().await;
    let run = storage.scan_run();
    run.try_start(1_000).await.expect("the run starts");
    run.add_tidied_album(1_100).await.expect("one album");
    run.add_tidied_album(1_200).await.expect("another album");
    run.add_named_songs(11, 1_250).await.expect("its songs");
    run.add_named_songs(3, 1_260).await.expect("more songs");
    storage.close().await;

    let storage = Storage::open(&dir.path().join(DB_FILE_NAME))
        .await
        .expect("the database opens again");
    let run = storage.scan_run();
    let refused = !run.try_start(1_300).await.expect("a second start");
    let resumed = run.get().await.expect("the run reads");
    run.finish(ScanEnd::Completed, 1_400, None)
        .await
        .expect("the run ends");
    let ended = run.get().await.expect("the run reads");
    run.try_start(1_500).await.expect("a new run starts");
    let anew = run.get().await.expect("the run reads");

    assert_eq!(
        (true, (2, 14), Some(1_260), (2, 14), (0, 0)),
        (
            refused,
            (resumed.tidied_albums, resumed.named_songs),
            resumed.updated_at,
            (ended.tidied_albums, ended.named_songs),
            (anew.tidied_albums, anew.named_songs),
        ),
        "a running run keeps its counts through a restart, an ended one shows them, and only the \
         next run starts at none",
    );
    storage.close().await;
}

#[tokio::test]
async fn upsert_enqueues_a_pending_review_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    assert_eq!(
        ReviewStatus::Pending,
        row.state,
        "a freshly enqueued unit is pending"
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stored_guess_no_parsed_guess_reads_fails_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    sqlx::query("UPDATE scan_review_item SET parsed_guess = ?1 WHERE id = ?2")
        .bind(r#"{"type":"bogus"}"#)
        .bind(row.id)
        .execute(storage.pool().write())
        .await
        .expect("store a guess of no known type");
    let read = storage.scan_review_items().get(row.id).await;
    assert!(
        matches!(read, Err(StorageError::Json { .. })),
        "a guess of no known type is no ParsedGuess, got {read:?}"
    );
    storage.close().await;
}

#[tokio::test]
async fn upsert_is_idempotent_on_the_unit_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("first");
    storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("second");
    let count = storage
        .scan_review_items()
        .count_pending()
        .await
        .expect("count");
    assert_eq!(
        1, count,
        "a re-scan never double-enqueues the same unit path"
    );
    storage.close().await;
}

#[tokio::test]
async fn count_pending_since_counts_only_pending_rows_from_that_time() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let mut ids = Vec::new();
    for (path, created_at) in [("/tv/Old", 100), ("/tv/New", 200), ("/tv/Done", 300)] {
        let row = reviews
            .upsert(&NewScanReviewItem {
                created_at,
                ..no_match_unit(path)
            })
            .await
            .expect("upsert");
        ids.push(row.id);
    }
    reviews
        .resolve(ids[2], ReviewStatus::Skipped, 400)
        .await
        .expect("resolve");

    assert_eq!(
        (1, 2, 0),
        (
            reviews.count_pending_since(200).await.expect("since 200"),
            reviews.count_pending_since(100).await.expect("since 100"),
            reviews.count_pending_since(201).await.expect("since 201"),
        ),
        "only pending rows created at or after the time count",
    );
    storage.close().await;
}

#[tokio::test]
async fn upsert_refreshes_a_pending_row_with_the_new_candidates() {
    // A unit first written as a no-match (empty candidates) and later
    // re-searched must show the operator the candidates the second search
    // found, not the stale absence of them.
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("first");
    let refreshed = storage
        .scan_review_items()
        .upsert(&NewScanReviewItem {
            candidates: r#"[{"id":"tvdb:1"}]"#.to_owned(),
            created_at: 9_999,
            ..no_match_unit("/tv/Show (2019)")
        })
        .await
        .expect("second");
    assert_eq!(
        r#"[{"id":"tvdb:1"}]"#, refreshed.candidates,
        "the re-search replaced the empty candidate list",
    );
    assert_eq!(
        first.created_at, refreshed.created_at,
        "created_at is the unit's enqueue time and does not move",
    );
    storage.close().await;
}

#[tokio::test]
async fn upsert_leaves_a_resolved_row_untouched() {
    // The `WHERE state = 'pending'` guard: a rescan must never re-open a
    // decision the operator already made.
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("enqueue");
    storage
        .scan_review_items()
        .resolve(row.id, ReviewStatus::Skipped, 5_000)
        .await
        .expect("resolve");
    let after = storage
        .scan_review_items()
        .upsert(&NewScanReviewItem {
            candidates: r#"[{"id":"tvdb:1"}]"#.to_owned(),
            ..no_match_unit("/tv/Show (2019)")
        })
        .await
        .expect("rescan");
    assert_eq!(
        ReviewStatus::Skipped,
        after.state,
        "the operator's decision stands",
    );
    assert_eq!(
        "[]", after.candidates,
        "and nothing about the resolved row was rewritten",
    );
    assert_eq!(
        Some(5_000),
        after.resolved_at,
        "including when it was decided",
    );
    storage.close().await;
}

#[tokio::test]
async fn no_match_unit_is_stored_with_empty_candidates() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    assert_eq!(
        "[]", row.candidates,
        "a no-match unit carries an empty candidate list"
    );
    storage.close().await;
}

#[tokio::test]
async fn by_path_finds_the_per_unit_resume_record() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    let found = storage
        .scan_review_items()
        .by_path("/tv/Show (2019)")
        .await
        .expect("by_path");
    assert!(
        found.is_some(),
        "an enqueued unit is a completed-unit resume record"
    );
    storage.close().await;
}

#[tokio::test]
async fn get_by_id_finds_the_row_and_misses_an_unknown_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    let found = storage.scan_review_items().get(row.id).await.expect("get");
    assert_eq!(
        Some(row.id),
        found.map(|item| item.id),
        "get resolves the row the decision endpoint names"
    );
    let missing = storage.scan_review_items().get(999_999).await.expect("get");
    assert!(
        missing.is_none(),
        "an unknown id is a 404 for the decision endpoint"
    );
    storage.close().await;
}

#[tokio::test]
async fn list_is_paginated() {
    let TestStorage { storage, dir: _dir } = storage().await;
    for n in 0..5 {
        storage
            .scan_review_items()
            .upsert(&no_match_unit(&format!("/tv/Show {n}")))
            .await
            .expect("upsert");
    }
    let page = storage
        .scan_review_items()
        .list_pending(2, 0)
        .await
        .expect("list");
    assert_eq!(
        2,
        page.len(),
        "the review list returns a bounded page, never the full set"
    );
    storage.close().await;
}

#[tokio::test]
async fn list_and_count_return_only_pending_rows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let mut ids = Vec::new();
    for n in 0..4 {
        let row = reviews
            .upsert(&no_match_unit(&format!("/tv/Show {n}")))
            .await
            .expect("upsert");
        ids.push(row.id);
    }
    reviews
        .resolve(ids[0], ReviewStatus::Adopted, 2_000)
        .await
        .expect("adopt the first row");
    reviews
        .resolve(ids[2], ReviewStatus::Skipped, 2_000)
        .await
        .expect("skip the third row");
    let listed: Vec<i64> = reviews
        .list_pending(10, 0)
        .await
        .expect("list")
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(
        vec![ids[1], ids[3]],
        listed,
        "the queue lists only the pending rows, in enqueue order",
    );
    assert_eq!(
        2,
        reviews.count_pending().await.expect("count"),
        "the queue's total counts only the pending rows",
    );
    storage.close().await;
}

#[tokio::test]
async fn resolve_marks_a_row_terminal() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let row = storage
        .scan_review_items()
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    storage
        .scan_review_items()
        .resolve(row.id, ReviewStatus::Skipped, 2_000)
        .await
        .expect("resolve");
    let reread = storage
        .scan_review_items()
        .by_path("/tv/Show (2019)")
        .await
        .expect("by_path")
        .expect("row");
    assert_eq!(
        ReviewStatus::Skipped,
        reread.state,
        "a resolved row leaves the pending queue"
    );
    storage.close().await;
}

#[tokio::test]
async fn resolve_leaves_a_row_that_is_no_longer_pending_as_it_stands() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let row = reviews
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    let first = reviews
        .resolve(row.id, ReviewStatus::Skipped, 2_000)
        .await
        .expect("the first decision resolves the row");
    let decided = reviews.get(row.id).await.expect("get");
    let second = reviews
        .resolve(row.id, ReviewStatus::Adopted, 3_000)
        .await
        .expect("a second decision on the same row");
    assert_eq!(
        (true, false, decided),
        (first, second, reviews.get(row.id).await.expect("get")),
        "the first decision and its time stand; a row no longer pending is not resolved again, \
             and the call says so",
    );
    storage.close().await;
}

#[tokio::test]
async fn record_refusal_keeps_the_last_refused_apply_on_a_pending_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let row = reviews
        .upsert(&no_match_unit("/music/Artist/Album"))
        .await
        .expect("upsert");
    let first = ReviewRefusal {
        message: "the metadata provider did not answer".to_owned(),
        refused_at: 2_000,
        candidate_id: "mbid:a:b".to_owned(),
        files: "[]".to_owned(),
        retryable: true,
    };
    let last = ReviewRefusal {
        message: "no file in the folder was recorded on the chosen album".to_owned(),
        refused_at: 3_000,
        candidate_id: "mbid:c:d".to_owned(),
        files: r#"[{"file":"01 - Track.flac","reason":"its tags name another album"}]"#.to_owned(),
        retryable: false,
    };
    reviews
        .record_refusal(row.id, &first)
        .await
        .expect("the first refusal is recorded");
    reviews
        .record_refusal(row.id, &last)
        .await
        .expect("the second refusal is recorded");
    let reread = reviews.get(row.id).await.expect("get").expect("row");
    assert_eq!(
        (None, Some(last), ReviewStatus::Pending),
        (row.last_refusal, reread.last_refusal, reread.state),
        "a fresh row carries no refusal, and the last refused Apply replaces the one before \
             while the row stays pending",
    );
    storage.close().await;
}

#[tokio::test]
async fn record_refusal_leaves_a_resolved_row_as_it_stands() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let row = reviews
        .upsert(&no_match_unit("/music/Artist/Album"))
        .await
        .expect("upsert");
    reviews
        .resolve(row.id, ReviewStatus::Adopted, 2_000)
        .await
        .expect("resolve");
    let decided = reviews.get(row.id).await.expect("get");
    reviews
        .record_refusal(
            row.id,
            &ReviewRefusal {
                message: "late refusal".to_owned(),
                refused_at: 3_000,
                candidate_id: "mbid:a:b".to_owned(),
                files: "[]".to_owned(),
                retryable: false,
            },
        )
        .await
        .expect("record_refusal on a resolved row");
    assert_eq!(
        decided,
        reviews.get(row.id).await.expect("get"),
        "a refusal never lands on a row that is no longer pending",
    );
    storage.close().await;
}

#[tokio::test]
async fn clear_refusal_clears_only_a_pending_rows_refusal() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let refusal = ReviewRefusal {
        message: "the metadata provider did not answer".to_owned(),
        refused_at: 2_000,
        candidate_id: "mbid:a:b".to_owned(),
        files: "[]".to_owned(),
        retryable: true,
    };
    let mut rows = Vec::new();
    for path in ["/music/Artist/Pending", "/music/Artist/Resolved"] {
        let row = reviews.upsert(&no_match_unit(path)).await.expect("upsert");
        reviews
            .record_refusal(row.id, &refusal)
            .await
            .expect("record_refusal");
        rows.push(row.id);
    }
    reviews
        .resolve(rows[1], ReviewStatus::Skipped, 3_000)
        .await
        .expect("resolve");
    for id in &rows {
        reviews.clear_refusal(*id).await.expect("clear_refusal");
    }
    let mut refusals = Vec::new();
    for id in &rows {
        refusals.push(
            reviews
                .get(*id)
                .await
                .expect("get")
                .expect("row")
                .last_refusal,
        );
    }
    assert_eq!(
        vec![None, Some(refusal)],
        refusals,
        "the pending row's refusal is cleared; a row no longer pending keeps its own",
    );
    storage.close().await;
}

#[tokio::test]
async fn replace_candidates_replaces_only_a_pending_rows_candidates() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let pending = reviews
        .upsert(&no_match_unit("/music/Artist/Album"))
        .await
        .expect("upsert");
    let resolved = reviews
        .upsert(&no_match_unit("/music/Artist/Other"))
        .await
        .expect("upsert");
    reviews
        .resolve(resolved.id, ReviewStatus::Skipped, 2_000)
        .await
        .expect("resolve");
    let searched = r#"[{"id":"mbid:a:b"}]"#;
    let guess = ParsedGuess::Track {
        artist: "Artist".to_owned(),
        album: "Album".to_owned(),
        album_year: None,
        track_number: None,
    };
    let replaced = (
        reviews
            .replace_candidates(pending.id, Some(&guess), searched)
            .await
            .expect("replace on a pending row"),
        reviews
            .replace_candidates(resolved.id, Some(&guess), searched)
            .await
            .expect("replace on a resolved row"),
    );
    let pending = reviews.get(pending.id).await.expect("get").expect("row");
    let resolved = reviews.get(resolved.id).await.expect("get").expect("row");
    assert_eq!(
        (
            (true, false),
            (Some(guess), searched.to_owned()),
            (Some(show_guess()), "[]".to_owned()),
        ),
        (
            replaced,
            (pending.parsed_guess, pending.candidates),
            (resolved.parsed_guess, resolved.candidates),
        ),
        "a pending row takes the new guess and candidates; a resolved one keeps its own",
    );
    storage.close().await;
}

// A film's file at `/movies/Held.mkv`, an episode's under `/tv/Held` and a
// song's under `/music/Artist/Held` and under `/music/Artist/Album 2`.
async fn record_files(storage: &Storage) {
    for kind in [GrabTargetKind::Movie, GrabTargetKind::Album] {
        test_util::seed_title(storage, GrabTarget { kind, id: 1 }).await;
    }
    sqlx::raw_sql(
        "INSERT INTO movie_files (movie_id, path, size_bytes, quality, added_at)
         VALUES (1, '/movies/Held.mkv', 1, 'Unknown', 1);
         INSERT INTO episode_files (path, size_bytes, imported_at)
         VALUES ('/tv/Held/Season 01/S01E01.mkv', 1, 1);
         INSERT INTO tracks (id, album_id, disc_number, track_number, title)
         VALUES (1, 1, 1, 1, 'Song');
         INSERT INTO track_files (track_id, path, size_bytes, imported_at)
         VALUES (1, '/music/Artist/Held/CD1/01 Song.flac', 1, 1),
                (1, '/music/Artist/Album 2/01 Song.flac', 1, 1);",
    )
    .execute(storage.pool().write())
    .await
    .expect("the library records the files");
}

#[tokio::test]
async fn reopen_undone_puts_back_the_adopted_units_the_library_records_no_file_of() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    record_files(&storage).await;
    let undone = ["/movies/Lost.mkv", "/tv/Lost", "/music/Artist/Album"];
    let held = ["/movies/Held.mkv", "/tv/Held", "/music/Artist/Held"];
    let skipped = "/music/Artist/Skipped";
    let not_asked_about = "/music/Artist/Elsewhere";
    for path in undone.into_iter().chain(held).chain([not_asked_about]) {
        let row = reviews.upsert(&no_match_unit(path)).await.expect("upsert");
        reviews
            .resolve(row.id, ReviewStatus::Adopted, 2_000)
            .await
            .expect("adopt");
    }
    let row = reviews
        .upsert(&no_match_unit(skipped))
        .await
        .expect("upsert");
    reviews
        .resolve(row.id, ReviewStatus::Skipped, 2_000)
        .await
        .expect("skip");
    let asked: Vec<&str> = undone.into_iter().chain(held).chain([skipped]).collect();

    let mut reopened = reviews.reopen_undone(&asked).await.expect("reopen");
    let again = reviews.reopen_undone(&asked).await.expect("reopen again");

    reopened.sort();
    let mut expected = undone.map(str::to_owned).to_vec();
    expected.sort();
    let pending: Vec<(String, bool)> = reviews
        .list_pending(10, 0)
        .await
        .expect("list")
        .into_iter()
        .map(|row| (row.path.clone(), row.is_adoption_undone()))
        .collect();
    assert_eq!(
        (
            expected,
            Vec::<String>::new(),
            undone.map(|path| (path.to_owned(), true)).to_vec(),
        ),
        (reopened, again, pending),
        "a folder is not held by the files of one whose name goes on after its own",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_undone_adoption_forgets_its_refusal_is_never_due_and_can_be_adopted_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let path = "/music/Artist/Album";
    let id = reviews
        .upsert(&music_unit(path, 1))
        .await
        .expect("upsert")
        .id;
    reviews
        .record_refusal(
            id,
            &ReviewRefusal {
                message: "the metadata provider did not answer".to_owned(),
                refused_at: 1_000,
                candidate_id: "mbid:a:b".to_owned(),
                files: "[]".to_owned(),
                retryable: true,
            },
        )
        .await
        .expect("record_refusal");
    reviews
        .resolve(id, ReviewStatus::Adopted, 2_000)
        .await
        .expect("adopt");

    reviews.reopen_undone(&[path]).await.expect("reopen");

    let undone = reviews.get(id).await.expect("get").expect("row");
    let long_after = 9_000;
    let due = (
        reviews
            .due_pending(ReviewMedia::Music, long_after)
            .await
            .expect("due"),
        reviews.due(id, long_after).await.expect("due"),
    );
    let searched = reviews
        .upsert(&music_unit(path, 3_000))
        .await
        .expect("a scan searches it again");
    let adopted = reviews
        .resolve(id, ReviewStatus::Adopted, 4_000)
        .await
        .expect("adopt again");
    let decided = reviews.get(id).await.expect("get").expect("row");
    assert_eq!(
        (
            (ReviewStatus::Pending, None),
            (Vec::new(), None),
            true,
            (true, ReviewStatus::Adopted, Some(4_000), false),
        ),
        (
            (undone.state, undone.last_refusal),
            due,
            searched.is_adoption_undone(),
            (
                adopted,
                decided.state,
                decided.resolved_at,
                decided.is_adoption_undone(),
            ),
        ),
    );
    storage.close().await;
}

fn music_unit(path: &str, created_at: i64) -> NewScanReviewItem {
    NewScanReviewItem {
        media_type: ReviewMedia::Music,
        path: path.to_owned(),
        parsed_guess: None,
        candidates: "[]".to_owned(),
        created_at,
    }
}

#[tokio::test]
async fn a_row_the_scan_writes_is_judged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    reviews
        .upsert(&music_unit("/music/Artist/Album", 1))
        .await
        .expect("upsert");

    assert_eq!(
        Vec::<i64>::new(),
        reviews
            .due_pending(ReviewMedia::Music, 1)
            .await
            .expect("due"),
        "a row the scan writes carries its judgement",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_row_judged_before_the_cutoff_is_due_again_and_one_judged_since_is_not() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let stale = reviews
        .upsert(&music_unit("/music/Artist/Stale", 1))
        .await
        .expect("upsert")
        .id;
    let fresh = reviews
        .upsert(&music_unit("/music/Artist/Fresh", 2))
        .await
        .expect("upsert")
        .id;
    reviews.mark_judged(stale, 99).await.expect("mark judged");
    reviews.mark_judged(fresh, 100).await.expect("mark judged");

    assert_eq!(
        (vec![stale], Some(stale), None),
        (
            reviews
                .due_pending(ReviewMedia::Music, 100)
                .await
                .expect("due"),
            reviews
                .due(stale, 100)
                .await
                .expect("due")
                .map(|row| row.id),
            reviews
                .due(fresh, 100)
                .await
                .expect("due")
                .map(|row| row.id),
        ),
        "a row last judged before the cutoff is due again; one judged at the cutoff is not",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_due_rows_are_the_pending_ones_of_the_media_oldest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let mut ids = Vec::new();
    for (path, created_at) in [
        ("/music/Artist/Newer", 3),
        ("/music/Artist/Older", 2),
        ("/music/Artist/Resolved", 1),
        ("/music/Artist/Judged", 1),
    ] {
        ids.push(
            reviews
                .upsert(&music_unit(path, created_at))
                .await
                .expect("upsert")
                .id,
        );
    }
    reviews
        .upsert(&no_match_unit("/tv/Show (2019)"))
        .await
        .expect("upsert");
    sqlx::query("UPDATE scan_review_item SET auto_judged_at = NULL WHERE path <> ?1")
        .bind("/music/Artist/Judged")
        .execute(storage.pool().write())
        .await
        .expect("forget the judgements");
    reviews
        .resolve(ids[2], ReviewStatus::Skipped, 5)
        .await
        .expect("resolve");

    assert_eq!(
        (vec![ids[1], ids[0]], vec![Some(ids[1]), None, None]),
        (
            reviews
                .due_pending(ReviewMedia::Music, 1)
                .await
                .expect("due"),
            vec![
                reviews.due(ids[1], 1).await.expect("due").map(|row| row.id),
                reviews.due(ids[2], 1).await.expect("due").map(|row| row.id),
                reviews.due(ids[3], 1).await.expect("due").map(|row| row.id),
            ],
        ),
        "only the pending music rows no judgement stamped are due, oldest first, and a \
             resolved row or one judged at the cutoff reads as none",
    );
    storage.close().await;
}

#[tokio::test]
async fn mark_judged_takes_a_row_out_of_the_due_ones() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let reviews = storage.scan_review_items();
    let id = reviews
        .upsert(&music_unit("/music/Artist/Album", 1))
        .await
        .expect("upsert")
        .id;
    sqlx::query("UPDATE scan_review_item SET auto_judged_at = NULL")
        .execute(storage.pool().write())
        .await
        .expect("forget the judgement");

    reviews.mark_judged(id, 9).await.expect("mark judged");

    assert_eq!(
        (Vec::<i64>::new(), None),
        (
            reviews
                .due_pending(ReviewMedia::Music, 9)
                .await
                .expect("due"),
            reviews.due(id, 9).await.expect("due"),
        ),
        "a row stamped at the cutoff is no longer due",
    );
    storage.close().await;
}
