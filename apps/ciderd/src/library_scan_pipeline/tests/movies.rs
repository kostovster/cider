use super::*;

// Confident movie end-to-end over a wiremocked TMDB provider: the
// file is adopted in place, and monitored flips once the file row lands.
#[tokio::test]
async fn movie_confident_adopts_the_file_in_place_and_flips_monitored() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    let mkv = unit.key.clone();

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process movie unit");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "a single exact-title candidate is confident",
    );

    let movie = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb id"))
        .await
        .expect("by_tmdb_id")
        .expect("the confident movie was added by provider id");
    assert!(
        storage
            .movie_files()
            .by_path(&mkv)
            .await
            .expect("by_path")
            .is_some(),
        "the confident unit's movie file was adopted in place",
    );
    assert!(
        movie.monitored,
        "adopt landed the file, so monitored was flipped",
    );
}

#[tokio::test]
async fn a_scene_named_movie_folder_is_confident_against_its_title() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let movie_dir = dir
        .path()
        .join("movies")
        .join("Film.2020.1080p.BluRay.x264-GRP");
    fs::create_dir_all(&movie_dir).expect("the movie folder is created");
    let mkv = movie_dir.join("Film.2020.1080p.BluRay.x264-GRP.mkv");
    fs::write(&mkv, b"x").expect("the movie file is written");
    let unit = ScanUnit {
        media_type: MediaType::Movies,
        key: utf8(&mkv),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("the movie unit is processed");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "`Film.2020.1080p…` reads as `Film` of 2020 and matches the TMDB `Film` (2020)",
    );
    assert!(
        storage
            .movie_files()
            .by_path(mkv.to_str().expect("the staged path is UTF-8"))
            .await
            .expect("the movie file lookup succeeds")
            .is_some(),
        "the confident unit's file was adopted in place",
    );
}

// Re-adopting a movie file that is already recorded imports nothing, so it
// monitors nothing: the movie the operator (or the cutoff rule) unmonitored
// after the first scan stays unmonitored.
#[tokio::test]
async fn re_adopting_a_recorded_movie_file_keeps_the_movie_unmonitored() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    pipeline.process(&unit, 1_000).await.expect("first scan");
    let tmdb_id = TmdbId::try_from(MOVIE_TMDB).expect("tmdb id");
    let movie = storage
        .movies()
        .by_tmdb_id(tmdb_id)
        .await
        .expect("by_tmdb_id")
        .expect("the first scan added the movie");
    storage
        .movies()
        .set_monitored(movie.id, false)
        .await
        .expect("the operator unmonitors the movie");

    pipeline.process(&unit, 2_000).await.expect("re-adopt");

    let movie = storage
        .movies()
        .by_tmdb_id(tmdb_id)
        .await
        .expect("by_tmdb_id")
        .expect("the movie is still in the library");
    assert!(
        !movie.monitored,
        "the file was already recorded, so the re-adopt imported nothing and left the movie \
             unmonitored",
    );
}

const OTHER_MOVIE_TMDB: u32 = 551;

async fn record_for_another_movie(
    pipeline: &CiderScanPipeline,
    storage: &Storage,
    server: &MockServer,
    unit: &ScanUnit,
) {
    use cider_api::ScanReviewExecutor as _;

    Mock::given(method("GET"))
        .and(path(format!("/3/movie/{OTHER_MOVIE_TMDB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_detail_body()))
        .mount(server)
        .await;
    let item = review_row(
        storage,
        ReviewMedia::Movie,
        &unit.key,
        stored_listing(&[format!("tmdb:{OTHER_MOVIE_TMDB}")]),
        1_000,
    )
    .await;
    pipeline
        .adopt(
            &item,
            &candidate_ref(&format!("tmdb:{OTHER_MOVIE_TMDB}")),
            Timestamp::now(),
        )
        .await
        .expect("the other movie adopts the file");
}

#[tokio::test]
async fn a_confident_movie_unit_whose_file_another_movie_records_goes_to_review_with_its_match() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    record_for_another_movie(&pipeline, &storage, &server, &unit).await;

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process movie unit");

    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    assert_eq!(
        (
            UnitVerdict::NeedsReview,
            ReviewStatus::Pending,
            serde_json::json!([{
                "id": format!("tmdb:{MOVIE_TMDB}"),
                "title": "Film",
                "artist": null,
                "year": 2020,
                "poster_url": null,
                "score": 1.0,
                "release_type": null,
                "why": { "artist": null, "title": "matches", "year": "matches" },
            }]),
            Some((
                "the file in the folder is already recorded for another movie".to_owned(),
                format!("tmdb:{MOVIE_TMDB}"),
            )),
        ),
        (
            verdict,
            row.state,
            serde_json::from_str::<serde_json::Value>(&row.candidates).expect("candidates json"),
            row.last_refusal
                .map(|refusal| (refusal.message, refusal.candidate_id)),
        ),
        "the unit goes to review with its match and why",
    );
}

// A review Adopt of a movie unit whose file another movie records is refused
// with a 422 saying so, never reported adopted.
#[tokio::test]
async fn review_adopt_of_a_movie_whose_file_another_movie_records_answers_422_naming_why() {
    use cider_api::ScanReviewExecutor as _;

    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    record_for_another_movie(&pipeline, &storage, &server, &unit).await;
    let item = review_row(
        &storage,
        ReviewMedia::Movie,
        &unit.key,
        stored_listing(&[format!("tmdb:{MOVIE_TMDB}")]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(
            &item,
            &candidate_ref(&format!("tmdb:{MOVIE_TMDB}")),
            Timestamp::now(),
        )
        .await
        .expect_err("an adopt of another movie's file is refused");

    assert_eq!(
        (
            unprocessable("the file in the folder is already recorded for another movie"),
            false,
        ),
        (
            review_error_response(err).await,
            storage
                .movies()
                .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
                .await
                .expect("by_tmdb_id")
                .is_some(),
        ),
        "the refused adopt answers 422 with the sentence saying why and adds no movie",
    );
}

async fn add_movie_manually(storage: &Storage) {
    use cider_storage::NewMovie;

    let root = storage
        .root_folders()
        .list()
        .await
        .expect("roots")
        .into_iter()
        .next()
        .expect("the harness root");
    let profile = storage
        .quality_profiles()
        .list()
        .await
        .expect("profiles")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Movies)
        .expect("the seeded movie profile");
    storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(MOVIE_TMDB).expect("tmdb"),
            imdb_id: None,
            title: "Film".to_owned(),
            original_title: None,
            original_language: None,
            year: Some(2020),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            in_cinemas_at: None,
            digital_release_at: None,
            physical_release_at: None,
            added_at: Timestamp::now(),
        })
        .await
        .expect("the manual add stores the movie");
}

// A review Adopt whose movie a manual add stores while the adoption fetches
// the movie's detail adopts into that movie: the collision is not a failure.
// The detail answer is held until the manual add has stored the movie.
#[tokio::test]
async fn a_review_adopt_takes_the_movie_a_manual_add_stored_meanwhile() {
    use cider_api::ScanReviewExecutor as _;

    let server = MockServer::builder().start().await;
    let (requested, mut detail_requested) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    Mock::given(method("GET"))
        .and(path(format!("/3/movie/{MOVIE_TMDB}")))
        .respond_with(move |_request: &wiremock::Request| {
            requested
                .send(())
                .expect("the test awaits the detail request");
            released
                .lock()
                .expect("release lock")
                .recv()
                .expect("the test releases the detail answer");
            ResponseTemplate::new(200).set_body_json(movie_detail_body())
        })
        .with_priority(1)
        .mount(&server)
        .await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    let item = review_row(
        &storage,
        ReviewMedia::Movie,
        &unit.key,
        stored_listing(&[format!("tmdb:{MOVIE_TMDB}")]),
        1_000,
    )
    .await;
    let adopting = tokio::spawn(async move {
        pipeline
            .adopt(
                &item,
                &candidate_ref(&format!("tmdb:{MOVIE_TMDB}")),
                Timestamp::now(),
            )
            .await
    });
    tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, detail_requested.recv())
        .await
        .expect("the adoption fetches the movie's detail")
        .expect("the responder reports the request");

    add_movie_manually(&storage).await;
    release.send(()).expect("the responder holds the answer");
    let adopted = tokio::time::timeout(ADOPTION_DEADLOCK_GUARD, adopting)
        .await
        .expect("the adoption finishes")
        .expect("the adoption task");

    assert_eq!(
        (true, 1, 1),
        (
            adopted.is_ok(),
            storage
                .movies()
                .list(&cider_storage::MovieFilter::default())
                .await
                .expect("movies")
                .len(),
            storage
                .movie_files()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .into_iter()
                .count(),
        ),
        "the adoption took the movie the manual add stored and recorded its file: {adopted:?}",
    );
}

#[tokio::test]
async fn a_movie_the_scan_adds_is_told_to_open_lists() {
    let server = MockServer::start().await;
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) = movie_harness_telling(&server, library.clone()).await;

    pipeline
        .process(&stage_movie_unit(&dir), 1_000)
        .await
        .expect("process movie unit");

    let movie = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb id"))
        .await
        .expect("by_tmdb_id")
        .expect("the scan added the movie");
    assert_eq!(
        vec![added(MediaType::Movies, movie.id)],
        library.told(),
        "the movie the scan added is told to open lists once",
    );
}

#[tokio::test]
async fn a_file_the_scan_adopts_onto_a_held_movie_is_told_to_its_open_page() {
    let server = MockServer::start().await;
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) = movie_harness_telling(&server, library.clone()).await;
    add_movie_manually(&storage).await;

    pipeline
        .process(&stage_movie_unit(&dir), 1_000)
        .await
        .expect("process movie unit");

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Movies,
            LibraryChangeAction::Changed,
            1,
        )],
        library.told(),
    );
}
