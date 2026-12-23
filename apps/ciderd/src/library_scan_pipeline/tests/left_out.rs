use super::*;

fn stage_unit_with_an_unmatched_file(dir: &TempDir) -> ScanUnit {
    let mut unit = stage_album_unit(dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let other = unit.key_path().join("02 - Other.flac");
    write_flac_numbered(&other, 2, "Other", MUSIC_ALBUM, RELEASE_GROUP_MB);
    unit.files.push(utf8(&other));
    unit
}

// A confident unit none of whose files matches a track of its album adopts
// nothing: it goes to review carrying its match first and then the other
// candidates the search offered (here the album its file is tagged for),
// never counted confident and searched again on every rescan.
#[tokio::test]
async fn a_confident_unit_that_records_no_file_goes_to_review_with_its_match() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_gap_unit_holding_another_albums_file(&dir);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "a confident unit that records no file is not counted confident",
    );
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    let candidates: serde_json::Value =
        serde_json::from_str(&row.candidates).expect("candidates json");
    assert_eq!(
        serde_json::json!([
            {
                "id": format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
                "title": GAP_MUSIC_ALBUM,
                "artist": MUSIC_ARTIST,
                "year": 2019,
                "poster_url": cover_art(GAP_RELEASE_GROUP_MB),
                "score": 1.0,
                "release_type": "Album",
                "why": { "artist": "matches", "title": "matches", "year": "matches" },
            },
            {
                "id": format!("mbid:{ARTIST_MB}:{OTHER_RELEASE_GROUP_MB}"),
                "title": OTHER_MUSIC_ALBUM,
                "artist": MUSIC_ARTIST,
                "year": 2021,
                "poster_url": cover_art(OTHER_RELEASE_GROUP_MB),
                "score": 1.0,
                "release_type": "Album",
                "why": { "artist": "matches", "title": "matches", "year": "differs" },
            },
        ]),
        candidates,
        "the review row carries the confident match with its score, then the album the \
             unit's file's album tag names, scored by that name",
    );
}

#[tokio::test]
async fn a_confident_unit_whose_files_are_tagged_for_another_album_keeps_why_on_its_row() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_gap_unit_holding_another_albums_file(&dir);

    pipeline.process(&unit, 1_000).await.expect("music pass");

    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    let refusal = row.last_refusal.map(|refusal| {
        (
            refusal.message,
            refusal.refused_at,
            refusal.candidate_id,
            serde_json::from_str::<serde_json::Value>(&refusal.files).expect("files json"),
        )
    });
    assert_eq!(
        Some((
            "no file in the folder was recorded on the chosen album: its tags name another \
                 album (1 file): \"01 - Track.flac\""
                .to_owned(),
            1_000,
            format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
            serde_json::json!([{
                "file": "01 - Track.flac",
                "reason": "its tags name another album",
                "cause": "tagged_for_another_album",
            }]),
        )),
        refusal,
        "the row keeps the refusal of its confident match, naming the file and its cause",
    );
}

#[tokio::test]
async fn a_confident_unit_recorded_in_part_on_a_rescan_keeps_no_earlier_refusal() {
    let (pipeline, storage, dir) = music_harness().await;
    let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
    pipeline
        .process(&unit, 1_000)
        .await
        .expect("first music pass");
    let key = unit.key.clone();
    let first = storage
        .scan_review_items()
        .by_path(&key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    assert!(
        first.last_refusal.is_some(),
        "the first pass keeps its refusal"
    );

    // The operator fixes the file's tags; the folder also holds one file no
    // track of the album lists, so the rescan records the unit in part.
    write_flac_track(
        Path::new(&unit.files[0]),
        GAP_MUSIC_ALBUM,
        GAP_RELEASE_GROUP_MB,
    );
    let other = unit.key_path().join("02 - Other.flac");
    write_flac_numbered(&other, 2, "Other", GAP_MUSIC_ALBUM, GAP_RELEASE_GROUP_MB);
    unit.files.push(utf8(&other));
    let verdict = pipeline
        .process(&unit, 2_000)
        .await
        .expect("second music pass");

    let row = storage
        .scan_review_items()
        .by_path(&key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    assert_eq!(
        (UnitVerdict::NeedsReview, None),
        (verdict, row.last_refusal.map(|refusal| refusal.message)),
        "a unit the rescan recorded in part keeps no refusal, so Adopt stays on for its pick",
    );
}

// A confident unit one of whose files matches no track of its album goes to
// review with its match, never counted confident, and its album stays
// unmonitored.
#[tokio::test]
async fn a_confident_unit_leaving_a_file_unrecorded_goes_to_review_unmonitored() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_unit_with_an_unmatched_file(&dir);
    let flac = unit
        .files
        .first()
        .cloned()
        .expect("the matching track file");

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "a unit the adoption could not record whole is not counted confident",
    );
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    let candidates: serde_json::Value =
        serde_json::from_str(&row.candidates).expect("candidates json");
    assert_eq!(
        (
            ReviewStatus::Pending,
            serde_json::json!([{
                "id": format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
                "title": MUSIC_ALBUM,
                "artist": MUSIC_ARTIST,
                "year": 2020,
                "poster_url": cover_art(RELEASE_GROUP_MB),
                "score": 1.0,
                "release_type": "Album",
                "why": { "artist": "matches", "title": "matches", "year": "matches" },
            }]),
        ),
        (row.state, candidates),
        "the review row is pending with the confident match, so no rescan searches the unit again",
    );
    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the matching file was recorded",
    );
    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the adoption added the album");
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, false)]),
        monitored_albums(&storage, album.artist_id).await,
        "the album stays unmonitored",
    );
}

// A review Adopt of a unit whose every file another album records is refused
// with the 422 saying no file matched the chosen album, and leaves no album
// behind.
#[tokio::test]
async fn review_adopt_whose_files_are_recorded_on_another_album_answers_422() {
    use axum::response::IntoResponse as _;
    use cider_api::ScanReviewExecutor as _;
    use cider_common::error::CiderError;
    use cider_storage::NewTrackFile;
    use serde_json::Value;

    let (pipeline, storage, dir) = music_harness().await;
    let other_unit = stage_album_unit(&dir, OTHER_MUSIC_ALBUM, 2021, OTHER_RELEASE_GROUP_MB);
    pipeline
        .process(&other_unit, 1_000)
        .await
        .expect("the other album's scan");
    let other = storage
        .albums()
        .by_mb_id(&mbid(OTHER_RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the scan added the other album");
    let other_track = storage
        .tracks()
        .by_album(other.id)
        .await
        .expect("tracks")
        .remove(0);
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let flac = unit.files.first().cloned().expect("the staged track file");
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: other_track.id,
            path: flac.clone(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("the other album records the unit's file");
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        2_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt that records nothing on the chosen album is refused");
    let response = CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({
                "code": "unprocessable",
                "message": "no file in the folder was recorded on the chosen album: \
                                another album records it (1 file): \"01 - Track.flac\"",
            }),
            None,
        ),
        (
            status,
            body,
            storage
                .albums()
                .by_mb_id(&mbid(RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "the refused adopt says why and leaves no album behind",
    );
}

#[tokio::test]
async fn a_refused_adopt_names_a_file_tagged_for_another_album() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_gap_unit_holding_another_albums_file(&dir);
    let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
        .await
        .expect_err("an adopt that records no file is refused");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({
                "code": "unprocessable",
                "message": "no file in the folder was recorded on the chosen album: \
                                its tags name another album (1 file): \"01 - Track.flac\"",
            }),
        ),
        (status, body),
        "the refused adopt answers 422 with the sentence saying why",
    );
    assert!(
        storage
            .albums()
            .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .is_none(),
        "the refused adopt leaves no album behind",
    );
}

#[tokio::test]
async fn a_review_adopt_reports_the_files_it_left_out() {
    use cider_api::{AdoptionOutcome, AlbumAdoption, UnrecordedCause, UnrecordedFile};

    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_unit_with_an_unmatched_file(&dir);
    let flac = unit
        .files
        .first()
        .cloned()
        .expect("the matching track file");
    let outcome = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
        .await
        .expect("review adopt");

    assert!(
        storage
            .track_files()
            .by_path(&flac)
            .await
            .expect("by_path")
            .is_some(),
        "the matching file was recorded",
    );
    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the adopt added the album");
    assert_eq!(
        flag_map(&[(MUSIC_ALBUM, false)]),
        monitored_albums(&storage, album.artist_id).await,
        "a file of the unit left unrecorded withholds the album's monitoring",
    );
    let left_out = UnrecordedFile::new(
        unit.key_path(),
        &unit.key_path().join("02 - Other.flac"),
        UnrecordedCause::NoSlot,
        None,
    )
    .expect("the left-out file lies in the unit folder");
    assert_eq!(
        AdoptionOutcome::Album(AlbumAdoption {
            album_id: album.id,
            artist: MUSIC_ARTIST.to_owned(),
            title: MUSIC_ALBUM.to_owned(),
            recorded: 1,
            already_recorded: 0,
            removed: 0,
            unrecorded: vec![left_out],
            monitored: false,
        }),
        outcome,
        "the Adopt answers the album, the file it recorded and the one it left out with why",
    );
}

#[tokio::test]
async fn a_review_adopt_counts_the_files_the_album_already_records() {
    use cider_api::{
        AdoptionOutcome, AlbumAdoption, ScanReviewExecutor as _, UnrecordedCause, UnrecordedFile,
    };

    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_unit_with_an_unmatched_file(&dir);
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;
    pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect("the first adopt records the matching file");

    let outcome = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect("a second adopt of the same unit");

    let album = storage
        .albums()
        .by_mb_id(&mbid(RELEASE_GROUP_MB))
        .await
        .expect("by_mb_id")
        .expect("the first adopt added the album");
    let left_out = UnrecordedFile::new(
        unit.key_path(),
        &unit.key_path().join("02 - Other.flac"),
        UnrecordedCause::NoSlot,
        None,
    )
    .expect("the left-out file lies in the unit folder");
    assert_eq!(
        AdoptionOutcome::Album(AlbumAdoption {
            album_id: album.id,
            artist: MUSIC_ARTIST.to_owned(),
            title: MUSIC_ALBUM.to_owned(),
            recorded: 0,
            already_recorded: 1,
            removed: 0,
            unrecorded: vec![left_out],
            monitored: false,
        }),
        outcome,
        "the second Adopt counts the file the first one recorded as already recorded",
    );
}

#[tokio::test]
async fn a_duplicate_refusal_names_the_held_track_and_both_lengths() {
    use cider_api::ScanReviewExecutor as _;
    use cider_storage::{NewTrack, NewTrackFile};

    let (pipeline, storage, dir) = music_harness().await;
    let album = seed_artist_with_album(&storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 7,
            title: "Lay It Down Re-Smoked".to_owned(),
            duration_ms: Some(407_000),
        })
        .await
        .expect("store the track");
    let artist_dir = dir.path().join("music").join(MUSIC_ARTIST);
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track.id,
            path: artist_dir
                .join("Album (2020)")
                .join("07 - Lay It Down Re-Smoked.flac")
                .to_string_lossy()
                .into_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("the track holds a file");
    let copy_dir = artist_dir.join("Urban Animal");
    fs::create_dir_all(&copy_dir).expect("mkdir the copy's folder");
    let copy = copy_dir.join("10 - Lay It Down Re-Smoked.flac");
    write_flac_lasting(&copy, 311_500, 7, "Lay It Down Re-Smoked");
    let unit = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&copy_dir),
        files: vec![utf8(&copy)],
    };
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt of a duplicate is refused");

    assert_eq!(
        unprocessable(
            "every file in the folder duplicates a track that already holds a file: its \
                 track already holds a file (1 file): \"10 - Lay It Down Re-Smoked.flac\" (this \
                 file is 5:11; track 7 \"Lay It Down Re-Smoked\" is 6:47 and held by \"07 - Lay \
                 It Down Re-Smoked.flac\")"
        ),
        review_error_response(err).await,
        "the refusal names the held track, both lengths and the file holding it",
    );
}

#[tokio::test]
async fn a_refused_adopt_names_at_most_three_files_per_cause() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = music_harness().await;
    let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
    for number in 2..=4 {
        let file = unit.key_path().join(format!("{number:02} - Track.flac"));
        write_flac_numbered(
            &file,
            number,
            "Elsewhere",
            OTHER_MUSIC_ALBUM,
            OTHER_RELEASE_GROUP_MB,
        );
        unit.files.push(utf8(&file));
    }
    let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt that records no file is refused");

    assert_eq!(
        unprocessable(
            "no file in the folder was recorded on the chosen album: its tags name another \
                 album (4 files): \"01 - Track.flac\", \"02 - Track.flac\", \"03 - Track.flac\" \
                 and 1 more"
        ),
        review_error_response(err).await,
        "the refusal names three of the four files and counts the fourth",
    );
}

#[tokio::test]
async fn a_refused_adopt_carries_every_left_out_files_cause() {
    use cider_api::{ScanReviewExecutor as _, UnrecordedCause, UnrecordedFile};

    let (pipeline, storage, dir) = music_harness().await;
    let mut unit = stage_gap_unit_holding_another_albums_file(&dir);
    for number in 2..=4 {
        let file = unit.key_path().join(format!("{number:02} - Track.flac"));
        write_flac_numbered(
            &file,
            number,
            "Elsewhere",
            OTHER_MUSIC_ALBUM,
            OTHER_RELEASE_GROUP_MB,
        );
        unit.files.push(utf8(&file));
    }
    let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt that records no file is refused");
    let ScanReviewError::NoFileMatched { files, .. } = err else {
        panic!("an adopt that records no file is refused as matching none: {err:?}");
    };

    let expected: Vec<UnrecordedFile> = unit
        .files
        .iter()
        .filter_map(|path| {
            UnrecordedFile::new(
                unit.key_path(),
                Path::new(path),
                UnrecordedCause::TaggedForAnotherAlbum,
                None,
            )
        })
        .collect();
    assert_eq!(
        expected, files,
        "the refusal carries all four left-out files, each with its cause, past the three \
             its sentence names",
    );
}

#[tokio::test]
async fn a_refused_adopt_keeps_a_no_slot_files_cause_code() {
    let (pipeline, storage, dir) = music_harness().await;
    let mut unit = stage_unit_with_an_unmatched_file(&dir);
    let matching = unit.files.remove(0);
    fs::remove_file(&matching).expect("the matching track file is removed");
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt that records no file is refused");
    let ScanReviewError::NoFileMatched { files, .. } = err else {
        panic!("an adopt that records no file is refused as matching none: {err:?}");
    };

    assert_eq!(
        serde_json::json!([{
            "file": "02 - Other.flac",
            "reason": "the album has no track at this disc and number, and none to relocate \
                           it to",
            "cause": "no_slot",
        }]),
        serde_json::to_value(&files).expect("the left-out files serialise"),
        "the files the row keeps from the refusal carry the no-slot cause beside its sentence",
    );
}

#[tokio::test]
async fn review_adopt_leaving_its_album_incomplete_records_the_file_and_keeps_the_album_unmonitored()
 {
    let (pipeline, storage, dir) = music_harness().await;
    let album = seed_album_with_tracks(&storage, &["Track", "Second"]).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
        .await
        .expect("review adopt");

    assert_eq!(
        (true, flag_map(&[(MUSIC_ALBUM, false)])),
        (
            records_every_file(&storage, &unit).await,
            monitored_albums(&storage, album.artist_id).await,
        ),
        "the folder's one file is recorded, and the second track, still without a file, \
             keeps the album unmonitored",
    );
}

// A review Adopt of a folder every file of which claims a track of the
// picked album that already holds a file, and of unknown length, so never
// the same content, is refused with a 422 saying so, and records nothing.
#[tokio::test]
async fn review_adopt_of_a_folder_of_unknown_length_copies_answers_422_naming_why() {
    use axum::response::IntoResponse as _;
    use cider_api::ScanReviewExecutor as _;
    use cider_common::error::CiderError;
    use serde_json::Value;

    let (pipeline, storage, dir) = music_harness().await;
    let first_scan = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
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
    write_flac_track(
        &copy_dir.join("01 Track.flac"),
        MUSIC_ALBUM,
        RELEASE_GROUP_MB,
    );
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        copy_dir.to_string_lossy(),
        stored_listing(&[&candidate]),
        2_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt of a duplicate copy is refused");
    let response = CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: Value = serde_json::from_slice(&bytes).expect("an error envelope");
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
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::json!({
                "code": "unprocessable",
                "message": "every file in the folder duplicates a track that already holds a \
                                file: its track already holds a file (1 file): \"01 Track.flac\" \
                                (this file is of unknown length; track 1 \"Track\" is of unknown \
                                length and held by \"01 - Track.flac\")",
            }),
            1,
        ),
        (
            status,
            body,
            storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files")
                .len(),
        ),
        "the refused adopt answers 422 with the sentence saying why and records nothing",
    );
}

// A review Adopt of a folder holding a copy of an adopted album settles it:
// the copy is deleted with its folder and the Adopt answers 200 saying so.
#[tokio::test]
async fn review_adopt_of_a_duplicate_folder_answers_200() {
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
    let candidate = format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        copy_dir.to_string_lossy(),
        stored_listing(&[&candidate]),
        2_000,
    )
    .await;

    let adopted = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect("an adopt of a duplicate copy settles it");

    assert!(
        matches!(
            &adopted,
            AdoptionOutcome::Album(album)
                if album.recorded == 0 && album.removed == 1 && album.unrecorded.is_empty()
        ),
        "the adopt records the copy as removed: {adopted:?}",
    );
    assert!(!copy_dir.exists(), "the copy's folder is gone");
}
