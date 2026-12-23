use super::*;

#[tokio::test]
async fn a_stored_album_whose_empty_tracks_take_every_file_is_adopted() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
    store_first_release_group(&storage, "Track").await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, [Some(1), None]),
        (verdict, files_per_release_group(&storage).await),
        "the stored album's empty track takes the file, so the unit is adopted onto it",
    );
}

#[tokio::test]
async fn a_stored_album_whose_only_fitting_track_holds_a_file_proves_nothing() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Intro"))).await;
    let track = store_first_release_group(&storage, "Track").await;
    record_on(
        &storage,
        &track,
        &dir.path().join("elsewhere/01 - Track.flac"),
    )
    .await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::NeedsReview, [Some(1), None]),
        (verdict, files_per_release_group(&storage).await),
        "the file fits only a track already holding a file, so the unit goes to review and \
             the album keeps its one file",
    );
}

#[tokio::test]
async fn a_unit_whose_every_file_the_album_records_proves_its_candidate() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
    let track = store_first_release_group(&storage, "Track").await;
    let unit = stage_unit_titled(&dir, "Track");
    record_on(&storage, &track, Path::new(&unit.files[0])).await;

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, [Some(1), None]),
        (verdict, files_per_release_group(&storage).await),
        "the album already records the folder's one file, so its candidate is proven and \
             nothing lands on the other",
    );
}

#[tokio::test]
async fn a_unit_file_another_album_records_proves_no_candidate() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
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
        .create(&cider_storage::NewTrack {
            album_id: other.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Track".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("store the track");
    let unit = stage_unit_titled(&dir, "Track");
    record_on(&storage, &held, Path::new(&unit.files[0])).await;

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::NeedsReview, [None, None]),
        (verdict, files_per_release_group(&storage).await),
        "another album records the folder's file, so neither candidate is proven",
    );
}

#[tokio::test]
async fn a_needs_review_unit_whose_files_land_on_its_second_candidate_is_adopted_onto_it() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, [None, Some(1)], None),
        (
            verdict,
            files_per_release_group(&storage).await,
            review_candidate_ids(&storage, &unit).await,
        ),
        "the second candidate's tracklist takes the folder's file, so the unit is adopted \
             onto it and writes no review row",
    );
}

#[tokio::test]
async fn a_needs_review_unit_whose_files_fit_no_candidate_goes_to_review() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Intro", "Outro"))).await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (
            UnitVerdict::NeedsReview,
            [None, None],
            Some(vec![
                music_candidate(FIRST_RELEASE_GROUP_MB),
                music_candidate(SECOND_RELEASE_GROUP_MB),
            ]),
        ),
        (
            verdict,
            files_per_release_group(&storage).await,
            review_candidate_ids(&storage, &unit).await,
        ),
        "no candidate's tracklist takes the file, so nothing is added and the unit waits \
             on review with both candidates",
    );
}

#[tokio::test]
async fn with_two_proven_candidates_the_first_in_review_order_is_adopted() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(twin_release_groups("Track", "Track"))).await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, [Some(1), None]),
        (verdict, files_per_release_group(&storage).await),
        "both tracklists take the file, so the first candidate in review order is adopted",
    );
}

#[tokio::test]
async fn a_confident_unit_whose_adoption_records_nothing_is_adopted_onto_a_proven_runner_up() {
    let (pipeline, storage, dir) = music_harness_with(Box::new(two_release_groups(
        &Listed {
            album: MUSIC_ALBUM,
            track: "Intro",
        },
        &Listed {
            album: "Albumen",
            track: "Track",
        },
    )))
    .await;
    let unit = stage_unit_titled(&dir, "Track");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (UnitVerdict::Confident, [None, Some(1)]),
        (verdict, files_per_release_group(&storage).await),
        "the confident pick records nothing and is removed again; the runner-up whose \
             tracklist takes the file is adopted",
    );
}
