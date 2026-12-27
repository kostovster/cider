use cider_api::ArtworkCache;

use super::super::plex_looks::CoverSources;
use super::*;

#[tokio::test]
async fn the_rejudge_pass_settles_a_pending_duplicate_row() {
    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    write_flac_lasting(Path::new(&first_scan.files[0]), 200_000, 1, "Track");
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let copy_dir = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join(MUSIC_ALBUM);
    fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
    write_flac_lasting(&copy_dir.join("01 Track.flac"), 200_000, 1, "Track");
    let candidate = serde_json::json!([{
        "id": format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
        "title": MUSIC_ALBUM,
        "artist": MUSIC_ARTIST,
        "score": 1.0,
    }]);
    let row = review_row(
        &storage,
        ReviewMedia::Music,
        copy_dir.to_string_lossy(),
        candidate.to_string(),
        2_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;
    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the first scan added the album");
    let track = storage
        .tracks()
        .by_album(album.id)
        .await
        .expect("tracks")
        .remove(0);

    assert_eq!(
        (
            1,
            ReviewStatus::Adopted,
            false,
            vec![first_scan.files[0].clone()]
        ),
        (
            tally.adopted,
            review_state_of(&storage, row).await,
            copy_dir.exists(),
            storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
        ),
        "the pending copy is proven by its held track, adopted, deleted with its folder, \
             and its row resolved",
    );
}

#[tokio::test]
async fn the_rejudge_pass_adopts_a_proven_row_keeps_an_unproven_one_and_never_touches_a_resolved_one()
 {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let proven = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2020)", "Track"),
    )
    .await;
    let unproven = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2021)", "Elsewhere"),
    )
    .await;
    let resolved_unit = stage_folder_titled(&dir, "Album (2019)", "Track");
    let resolved = twin_review_row(&storage, &resolved_unit).await;
    storage
        .scan_review_items()
        .resolve(resolved, ReviewStatus::Skipped, 1_500)
        .await
        .expect("skip the row");
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 1,
                kept: 1,
                unjudged: 0,
            },
            [
                ReviewStatus::Adopted,
                ReviewStatus::Pending,
                ReviewStatus::Skipped,
            ],
            Vec::<i64>::new(),
            [None, Some(1)],
            false,
        ),
        (
            tally,
            [
                review_state_of(&storage, proven).await,
                review_state_of(&storage, unproven).await,
                review_state_of(&storage, resolved).await,
            ],
            due_rows(&storage).await,
            files_per_release_group(&storage).await,
            storage
                .track_files()
                .by_path(&resolved_unit.files[0])
                .await
                .expect("by_path")
                .is_some(),
        ),
        "the proven row is adopted onto its second candidate and resolved, the unproven one \
             stays pending and stamped, and the skipped row's file stays unrecorded",
    );
}

#[tokio::test]
async fn a_reopened_skipped_row_is_judged_by_the_next_pass_and_one_whose_folder_is_gone_settles_back()
 {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let proven = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2020)", "Track"),
    )
    .await;
    let gone_unit = stage_folder_titled(&dir, "Album (2021)", "Track");
    let gone = twin_review_row(&storage, &gone_unit).await;
    for row in [proven, gone] {
        storage
            .scan_review_items()
            .resolve(row, ReviewStatus::Skipped, 1_500)
            .await
            .expect("skip the row");
    }
    fs::remove_dir_all(&gone_unit.key).expect("the skipped folder goes");
    cider_storage::test_util::reopen_skipped_music_reviews(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 1,
                adopted: 1,
                kept: 0,
                unjudged: 0,
            },
            [ReviewStatus::Adopted, ReviewStatus::Skipped],
        ),
        (
            tally,
            [
                review_state_of(&storage, proven).await,
                review_state_of(&storage, gone).await,
            ],
        ),
        "the upgrade's re-opened rows are judged by the next pass: the proven one is \
             adopted, and the one whose folder is gone settles back to skipped",
    );
}

#[tokio::test]
async fn a_row_the_provider_does_not_answer_for_stays_unjudged_for_the_next_pass() {
    let (pipeline, storage, dir) = music_harness_with(Box::new(
        twin_release_groups("Intro", "Track")
            .failing(MusicCall::Editions, FakeFailure::RateLimited),
    ))
    .await;
    let row = twin_review_row(
        &storage,
        &stage_folder_titled(&dir, "Album (2020)", "Track"),
    )
    .await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            ReviewStatus::Pending,
            vec![row],
        ),
        (
            tally,
            review_state_of(&storage, row).await,
            due_rows(&storage).await,
        ),
        "a rate-limited proof leaves the row pending and unjudged for the next pass",
    );
}

// The proof reads only editions, so a failing artist lookup fails the Adopt
// alone.
async fn rejudge_with_adopt_failing(
    failure: FakeFailure,
) -> (Rejudged, ReviewStatus, Vec<i64>, Option<bool>) {
    let (pipeline, storage, dir) = music_harness_with(Box::new(
        twin_release_groups("Intro", "Track").failing(MusicCall::Artist, failure),
    ))
    .await;
    let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    (
        tally,
        review_state_of(&storage, row).await,
        due_rows(&storage).await,
        storage
            .scan_review_items()
            .get(row)
            .await
            .expect("get")
            .expect("the row")
            .last_refusal
            .map(|refusal| refusal.retryable),
    )
}

#[tokio::test]
async fn a_proven_row_whose_adopt_the_provider_does_not_answer_stays_unjudged() {
    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            ReviewStatus::Pending,
            vec![1],
            Some(true),
        ),
        rejudge_with_adopt_failing(FakeFailure::RateLimited).await,
        "a 5xx Adopt after a passed proof leaves the row pending and unstamped, its \
             refusal kept as retryable",
    );
}

#[tokio::test]
async fn a_proven_row_whose_adopt_is_refused_is_kept_with_its_refusal() {
    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 1,
                unjudged: 0,
            },
            ReviewStatus::Pending,
            Vec::<i64>::new(),
            Some(false),
        ),
        rejudge_with_adopt_failing(FakeFailure::NotFound).await,
        "a 4xx Adopt after a passed proof keeps the row pending and stamped, its refusal \
             kept as not retryable",
    );
}

#[tokio::test]
async fn a_row_the_operator_skips_while_the_pass_proves_it_keeps_the_skip() {
    let decided: Arc<OnceLock<(Storage, i64)>> = Arc::new(OnceLock::new());
    let hook = Arc::clone(&decided);
    let provider = twin_release_groups("Intro", "Track").before_each_call(Arc::new(move |call| {
        let decided = Arc::clone(&hook);
        Box::pin(async move {
            if let (MusicCall::Editions, Some((storage, row))) = (call, decided.get()) {
                storage
                    .scan_review_items()
                    .resolve(*row, ReviewStatus::Skipped, 1_500)
                    .await
                    .expect("the operator skips the row");
            }
        })
    }));
    let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
    let unit = stage_folder_titled(&dir, "Album (2020)", "Track");
    let row = twin_review_row(&storage, &unit).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;
    assert!(
        decided.set((storage.clone(), row)).is_ok(),
        "the double is handed the row once",
    );

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 1,
                unjudged: 0,
            },
            ReviewStatus::Skipped,
            false,
        ),
        (
            tally,
            review_state_of(&storage, row).await,
            storage
                .track_files()
                .by_path(&unit.files[0])
                .await
                .expect("by_path")
                .is_some(),
        ),
        "a Skip made while the pass proves the row stands, and the pass records nothing",
    );
}

#[tokio::test]
async fn the_rejudge_pass_waits_while_a_scan_runs() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;
    assert!(
        storage.scan_run().try_start(1_000).await.expect("start"),
        "a scan starts",
    );
    let pipeline = Arc::new(pipeline);

    let while_scanning = tokio::time::timeout(
        Duration::from_millis(300),
        pipeline.rejudge_pending_reviews(),
    )
    .await;
    let held_back = (
        while_scanning.is_err(),
        review_state_of(&storage, row).await,
        files_per_release_group(&storage).await,
    );
    storage
        .scan_run()
        .finish(ScanEnd::Completed, 2_000, None)
        .await
        .expect("finish");
    let after = pipeline
        .rejudge_pending_reviews()
        .await
        .expect("the pass runs");

    assert_eq!(
        (
            (true, ReviewStatus::Pending, [None, None]),
            Rejudged {
                settled: 0,
                adopted: 1,
                kept: 0,
                unjudged: 0,
            },
        ),
        (held_back, after),
        "while a scan runs the pass judges nothing; once it ends the pass adopts the row",
    );
}

#[tokio::test]
async fn the_rejudge_pass_judges_no_row_while_music_is_unconfigured() {
    let (pipeline, storage, dir) = bare_pipeline().await;
    let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            vec![row],
        ),
        (tally, due_rows(&storage).await,),
        "with no music provider the pass judges nothing and stamps nothing",
    );
}

#[tokio::test]
async fn the_rejudge_pass_settles_a_row_whose_folder_is_gone() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    stage_unit_titled(&dir, "Track");
    let gone = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&music_folder(&dir, "Gone (2020)")),
        files: Vec::new(),
    };
    let row = twin_review_row(&storage, &gone).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 1,
                ..Rejudged::default()
            },
            ReviewStatus::Skipped,
            Vec::<i64>::new(),
        ),
        (
            tally,
            review_state_of(&storage, row).await,
            due_rows(&storage).await,
        ),
        "a row whose folder is gone under a mounted root leaves the queue",
    );
}

#[tokio::test]
async fn the_rejudge_pass_settles_a_row_whose_folder_holds_no_media() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let emptied = music_folder(&dir, "Emptied (2020)");
    fs::create_dir_all(&emptied).expect("mkdir album");
    fs::write(emptied.join("notes.txt"), b"x").expect("write a non-media file");
    let row = row_at(&storage, MediaType::Music, emptied).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "a folder left with no importable file leaves the queue",
    );
}

async fn gone_row_state_under(root: impl FnOnce(&Path)) -> ReviewStatus {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let row = row_at(
        &storage,
        MediaType::Music,
        music_folder(&dir, "Gone (2020)"),
    )
    .await;
    root(&dir.path().join("music"));

    rejudge(pipeline).await;

    review_state_of(&storage, row).await
}

#[tokio::test]
async fn the_rejudge_pass_settles_nothing_under_a_root_that_looks_unmounted() {
    assert_eq!(
        [ReviewStatus::Pending, ReviewStatus::Pending],
        [
            gone_row_state_under(|_empty| {}).await,
            gone_row_state_under(|root| fs::remove_dir(root).expect("remove the root")).await,
        ],
        "an empty or absent root folder exempts every row under it",
    );
}

#[tokio::test]
async fn a_row_whose_folder_cannot_be_read_is_left_pending() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let through_a_file = Path::new(&unit.files[0]).join("Inner");
    let row = row_at(&storage, MediaType::Music, through_a_file).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Pending,
        review_state_of(&storage, row).await,
        "a stat error other than not-found settles nothing",
    );
}

#[tokio::test]
async fn a_music_row_beside_a_file_whose_name_is_not_utf8_stays_pending_and_lists_its_track() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    fs::write(
        Path::new(&unit.key).join(OsStr::from_bytes(b"02 - \xff\xfe.flac")),
        media_files::bare_flac(),
    )
    .expect("write a file whose name is not UTF-8");
    let artist = seed_artist(&storage, ARTIST_MB, MUSIC_ARTIST).await;
    let other = seed_album(
        &storage,
        artist.id,
        OTHER_RELEASE_GROUP_MB,
        OTHER_MUSIC_ALBUM,
    )
    .await;
    let held = storage
        .tracks()
        .create(&NewTrack {
            album_id: other.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Track".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("store the track");
    record_on(&storage, &held, Path::new(&unit.files[0])).await;
    let item = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

    let listed = pipeline
        .files(&item)
        .await
        .map(|view| serde_json::to_value(view).expect("a files view serializes"))
        .map(|view| {
            view["files"]
                .as_array()
                .map(|files| {
                    files
                        .iter()
                        .map(|file| file["name"].as_str().unwrap_or_default().to_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
    rejudge(pipeline).await;

    assert_eq!(
        (
            Ok(vec!["01 - Track.flac".to_owned()]),
            ReviewStatus::Pending
        ),
        (
            listed.map_err(|err| format!("{err:?}")),
            review_state_of(&storage, item.id).await,
        ),
        "the folder is read only in part, so its one readable file, recorded elsewhere, \
             does not settle the row, while its listing names that file",
    );
}

#[tokio::test]
async fn a_music_row_whose_folder_is_a_link_to_a_folder_of_audio_is_left_pending() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let link = music_folder(&dir, "Linked (2020)");
    std::os::unix::fs::symlink(&unit.key, &link).expect("link to the album folder");
    let row = row_at(&storage, MediaType::Music, link).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Pending,
        review_state_of(&storage, row).await,
        "the key is read through its link, so the folder's audio keeps the row pending",
    );
}

async fn gone_rows_settled(gone: usize, present: usize) -> usize {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    for at in 0..present {
        let unit = stage_folder_titled(&dir, &format!("Album {at:02}"), "Track");
        row_at(&storage, MediaType::Music, PathBuf::from(unit.key)).await;
    }
    let mut rows = Vec::new();
    for at in 0..gone {
        let key = music_folder(&dir, &format!("Gone {at:02}"));
        rows.push(row_at(&storage, MediaType::Music, key).await);
    }

    rejudge(pipeline).await;

    let mut settled = 0;
    for row in rows {
        if review_state_of(&storage, row).await == ReviewStatus::Skipped {
            settled += 1;
        }
    }
    settled
}

#[tokio::test]
async fn the_rejudge_pass_settles_no_gone_row_under_a_root_that_lost_half_its_rows() {
    assert_eq!(
        (0, 9),
        (
            gone_rows_settled(10, 10).await,
            gone_rows_settled(9, 11).await
        ),
        "half of 20 pending rows gone holds the root back; fewer settle",
    );
}

#[tokio::test]
async fn the_rejudge_pass_settles_a_row_whose_files_are_all_recorded() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let track = store_first_release_group(&storage, "Track").await;
    record_on(&storage, &track, Path::new(&unit.files[0])).await;
    let row = twin_review_row(&storage, &unit).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "a folder every file of which the library records leaves the queue",
    );
}

#[tokio::test]
async fn the_scan_walk_settles_a_pending_row_whose_files_are_all_recorded() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let track = store_first_release_group(&storage, "Track").await;
    record_on(&storage, &track, Path::new(&unit.files[0])).await;
    let row = twin_review_row(&storage, &unit).await;
    let engine = LibraryScanEngine::new(
        storage.clone(),
        EventHub::new(),
        ScanLive::default(),
        FolderJudge::default(),
        Arc::new(pipeline),
        StopSignal::default(),
    );
    assert!(
        storage.scan_run().try_start(1_000).await.expect("start"),
        "a scan starts",
    );

    engine.scan_tick(1_100).await.expect("tick");

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "the walk meets a pending folder the library records whole and settles its row",
    );
}

#[tokio::test]
async fn the_rejudge_pass_leaves_a_resolved_row_whose_folder_is_gone_as_it_stands() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    stage_unit_titled(&dir, "Track");
    let row = row_at(
        &storage,
        MediaType::Music,
        music_folder(&dir, "Gone (2020)"),
    )
    .await;
    storage
        .scan_review_items()
        .resolve(row, ReviewStatus::Adopted, 1_500)
        .await
        .expect("adopt the row");

    rejudge(pipeline).await;

    let after = storage
        .scan_review_items()
        .get(row)
        .await
        .expect("get")
        .expect("the row");
    assert_eq!(
        (ReviewStatus::Adopted, Some(1_500)),
        (after.state, after.resolved_at),
        "a row already decided keeps its decision and its time",
    );
}

#[tokio::test]
async fn a_movie_row_whose_file_is_gone_is_settled() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    stage_movie_unit(&dir);
    let gone = dir
        .path()
        .join("movies")
        .join("Gone (2020)")
        .join("Gone (2020) Bluray-1080p.mkv");
    let row = row_at(&storage, MediaType::Movies, gone).await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "a movie row whose file is gone leaves the queue as a music row does",
    );
}

#[tokio::test]
async fn a_series_row_whose_folder_is_gone_is_settled() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    stage_show_unit(&dir);
    let row = row_at(
        &storage,
        MediaType::Tv,
        dir.path().join("tv").join("Gone Show"),
    )
    .await;

    rejudge(pipeline).await;

    assert_eq!(
        ReviewStatus::Skipped,
        review_state_of(&storage, row).await,
        "a series row whose folder is gone leaves the queue as a music row does",
    );
}

// Called only while the loop waits for its next tick: the clock is paused,
// moved on one repeat and resumed with no pass in flight, so no pool
// deadline passes under a database call, and the next pass runs on the
// real clock.
async fn repeat_once() {
    tokio::time::pause();
    tokio::time::advance(super::super::rejudge::REJUDGE_REPEAT).await;
    tokio::time::resume();
}

#[tokio::test]
async fn the_repeat_pass_judges_a_row_the_provider_left_unanswered_once_it_answers() {
    let provider = twin_release_groups("Intro", "Track").failing_first(
        MusicCall::Editions,
        FakeFailure::RateLimited,
        1,
    );
    let calls = provider.clone();
    let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
    let row = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let repeating = tokio::spawn(super::super::rejudge::run_review_rejudge(
        Arc::new(pipeline),
        None,
        CoverSources::new(ArtworkCache::new(PathBuf::new())),
    ));
    // The boot pass ends with the unanswered proof, so the loop already
    // waits for its next tick when the call is seen.
    let booted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
        while calls.calls(MusicCall::Editions) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let after_boot = review_state_of(&storage, row).await;
    let asked_at_boot = calls.calls(MusicCall::Editions);
    repeat_once().await;
    let judged = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
        while review_state_of(&storage, row).await == ReviewStatus::Pending {
            tokio::task::yield_now().await;
        }
    })
    .await;
    repeating.abort();

    assert_eq!(
        (
            true,
            ReviewStatus::Pending,
            1,
            true,
            ReviewStatus::Adopted,
            Vec::<i64>::new()
        ),
        (
            booted.is_ok(),
            after_boot,
            asked_at_boot,
            judged.is_ok(),
            review_state_of(&storage, row).await,
            due_rows(&storage).await,
        ),
        "the boot pass leaves the unanswered row pending, and the pass that repeats it \
             adopts the row and stamps it once the provider answers",
    );
}

#[tokio::test]
async fn the_repeat_pass_settles_a_row_whose_folder_went_away_after_boot() {
    let provider = twin_release_groups("Intro", "Outro");
    let calls = provider.clone();
    let (pipeline, storage, dir) = music_harness_with(Box::new(provider)).await;
    let marker = twin_review_row(&storage, &stage_unit_titled(&dir, "Track")).await;
    cider_storage::test_util::forget_scan_judgements(&storage).await;
    let moved = stage_folder_titled(&dir, "Moved (2020)", "Track");
    let row = row_at(&storage, MediaType::Music, PathBuf::from(&moved.key)).await;

    let repeating = tokio::spawn(super::super::rejudge::run_review_rejudge(
        Arc::new(pipeline),
        None,
        CoverSources::new(ArtworkCache::new(PathBuf::new())),
    ));
    // The boot pass ends by stamping the marker row it judged.
    let booted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
        while calls.calls(MusicCall::Editions) < 2 || !due_rows(&storage).await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let after_boot = review_state_of(&storage, row).await;
    fs::remove_dir_all(&moved.key).expect("the folder goes away");
    repeat_once().await;
    let settled = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, async {
        while review_state_of(&storage, row).await == ReviewStatus::Pending {
            tokio::task::yield_now().await;
        }
    })
    .await;
    repeating.abort();

    assert_eq!(
        (
            true,
            ReviewStatus::Pending,
            true,
            ReviewStatus::Skipped,
            ReviewStatus::Pending,
            Vec::<i64>::new()
        ),
        (
            booted.is_ok(),
            after_boot,
            settled.is_ok(),
            review_state_of(&storage, row).await,
            review_state_of(&storage, marker).await,
            due_rows(&storage).await,
        ),
        "with no row owed a judgement, the pass 15 minutes after boot settles a row \
             whose folder went away after the boot pass",
    );
}

#[tokio::test]
async fn the_rejudge_pass_leaves_a_row_it_cannot_read_unjudged() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let row = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        "not json".to_owned(),
        1_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            vec![row],
        ),
        (tally, due_rows(&storage).await,),
        "a row whose candidates cannot be read waits unstamped for the next pass",
    );
}

#[tokio::test]
async fn the_rejudge_pass_leaves_a_row_listing_an_unreadable_candidate_unjudged() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");
    let candidates = serde_json::json!([
        { "id": "mbid:not-an-id", "title": MUSIC_ALBUM, "score": 1.0 },
        { "id": music_candidate(SECOND_RELEASE_GROUP_MB), "title": MUSIC_ALBUM, "score": 1.0 },
    ]);
    let row = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        candidates.to_string(),
        1_000,
    )
    .await
    .id;
    cider_storage::test_util::forget_scan_judgements(&storage).await;

    let tally = rejudge(pipeline).await;

    assert_eq!(
        (
            Rejudged {
                settled: 0,
                adopted: 0,
                kept: 0,
                unjudged: 1,
            },
            (ReviewStatus::Pending, vec![row]),
        ),
        (
            tally,
            (
                review_state_of(&storage, row).await,
                due_rows(&storage).await
            ),
        ),
        "a stored candidate id that does not parse fails the row's candidates, which wait \
             unstamped, the next one untried",
    );
}
