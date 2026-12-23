use super::*;

// An operator can only adopt a candidate the scan actually surfaced: a
// well-formed id absent from the row's stored candidates is rejected before
// any entity is added.
#[tokio::test]
async fn review_adopt_rejects_a_candidate_absent_from_the_row() {
    use cider_api::{ScanReviewError, ScanReviewExecutor as _};

    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let item = review_row(
        &storage,
        ReviewMedia::Series,
        series_dir.to_string_lossy(),
        stored_listing(&["tvdb:999"]),
        1_000,
    )
    .await;

    let err = pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect_err("an unlisted candidate must be rejected");
    assert!(
        matches!(err, ScanReviewError::UnknownCandidate(_)),
        "a well-formed id absent from the row's candidates is UnknownCandidate, got {err:?}",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .is_none(),
        "no entity is added when the picked candidate is rejected",
    );
}

#[tokio::test]
async fn review_adopt_on_a_dark_leg_answers_503_naming_its_setting() {
    use axum::response::IntoResponse as _;
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = bare_pipeline().await;
    for (root, media) in [
        ("movies", MediaType::Movies),
        ("tv", MediaType::Tv),
        ("music", MediaType::Music),
    ] {
        add_root(&storage, &dir.path().join(root), media).await;
    }

    for (media_type, key, leaf, candidate, message) in [
        (
            ReviewMedia::Movie,
            "movies/Film (2020) Bluray-1080p.mkv",
            "movies/Film (2020) Bluray-1080p.mkv",
            format!("tmdb:{MOVIE_TMDB}"),
            "movie library disabled: set a TMDB API key in Settings → Media servers",
        ),
        (
            ReviewMedia::Series,
            "tv/Show (2019)",
            "tv/Show (2019)/S01E01 - Pilot.mkv",
            format!("tvdb:{SHOW_TVDB}"),
            "tv library disabled: set a TMDB API key in Settings → Media servers",
        ),
        (
            ReviewMedia::Music,
            "music/Artist/Album",
            "music/Artist/Album/01 - Track.flac",
            format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"),
            "music library disabled: set a MusicBrainz contact email in Settings → Media servers",
        ),
    ] {
        let leaf = dir.path().join(leaf);
        fs::create_dir_all(leaf.parent().expect("a leaf has a parent")).expect("mkdir");
        fs::write(&leaf, b"x").expect("write leaf");
        let item = review_row(
            &storage,
            media_type,
            dir.path().join(key).to_string_lossy(),
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;

        let err = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .expect_err("a dark leg cannot adopt");
        let response = cider_common::error::CiderError::from(err).into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
        assert_eq!(
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "code": "unavailable", "message": message }),
            ),
            (status, body),
            "a {} adopt on its dark leg answers 503 naming its setting",
            media_type.as_str(),
        );
    }
    storage.close().await;
}

// An unmounted disk leaves its empty mount point behind.
fn unmount(root: &Path) {
    fs::remove_dir_all(root).expect("the disk goes");
    fs::create_dir(root).expect("the empty mount point stays");
}

#[tokio::test]
async fn review_adopt_of_a_movie_row_whose_file_is_gone_answers_409_and_adds_no_movie() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    let candidate = format!("tmdb:{MOVIE_TMDB}");
    let item = review_row(
        &storage,
        ReviewMedia::Movie,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;
    fs::remove_file(&unit.key).expect("the movie file goes");

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("an adopt of a file that is gone is refused");

    assert_eq!(
        (
            ReviewAnswer {
                status: StatusCode::CONFLICT,
                envelope: serde_json::json!({
                    "code": "conflict",
                    "message": super::super::review::REVIEW_FOLDER_EMPTY,
                }),
            },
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
        "the refused adopt says the file is gone and adds no movie",
    );
}

#[tokio::test]
async fn review_adopt_of_a_movie_row_under_an_unmounted_root_answers_500_and_stays_retryable() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    let root = dir.path().join("movies");
    unmount(&root);

    let refused = refused_adopt(
        pipeline,
        &storage,
        MediaType::Movies,
        unit.key_path(),
        &format!("tmdb:{MOVIE_TMDB}"),
    )
    .await;

    assert_eq!(
        RefusedAdopt::unread(&root, super::super::review::REVIEW_ROOT_UNMOUNTED),
        refused,
        "a movie whose disk is unmounted is not gone: the log names the root folder",
    );
}

#[tokio::test]
async fn review_adopt_of_a_folder_gone_or_outside_every_root_answers_409_naming_why() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = music_harness().await;
    let gone = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join("Gone (2019)");
    let emptied = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join("Emptied (2019)");
    fs::create_dir_all(&emptied).expect("mkdir the emptied folder");
    let outside = dir
        .path()
        .join("elsewhere")
        .join(MUSIC_ARTIST)
        .join("Moved (2019)");
    fs::create_dir_all(&outside).expect("mkdir the folder outside every root");
    write_flac_track(
        &outside.join("01 - Track.flac"),
        GAP_MUSIC_ALBUM,
        GAP_RELEASE_GROUP_MB,
    );
    let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
    let mut answers = Vec::new();
    for folder in [&gone, &emptied, &outside] {
        let item = review_row(
            &storage,
            ReviewMedia::Music,
            folder.to_string_lossy(),
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        let refused = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await
            .map(|_adopted| ())
            .map_err(cider_common::error::CiderError::from);
        answers.push(refused.map_err(|err| (err.status(), err.public_message())));
    }

    let gone_answer = Err((
        axum::http::StatusCode::CONFLICT,
        super::super::review::REVIEW_FOLDER_EMPTY.to_owned(),
    ));
    assert_eq!(
        (
            vec![
                gone_answer.clone(),
                gone_answer,
                Err((
                    axum::http::StatusCode::CONFLICT,
                    super::super::review::REVIEW_FOLDER_OUTSIDE_ROOTS.to_owned(),
                )),
            ],
            true,
        ),
        (
            answers,
            storage.artists().list().await.expect("artists").is_empty()
        ),
        "a gone or emptied folder and one outside every root folder answer 409 saying so, \
             and nothing is added",
    );
}

#[tokio::test]
async fn review_adopt_of_a_folder_whose_stat_fails_answers_500_and_stays_retryable() {
    let (pipeline, storage, dir) = music_harness().await;
    let staged = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let through_a_file = Path::new(&staged.files[0]).join("Inner");

    let refused = refused_adopt(
        pipeline,
        &storage,
        MediaType::Music,
        &through_a_file,
        &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
    )
    .await;

    assert_eq!(
        RefusedAdopt::unread(&through_a_file, "Not a directory (os error 20)"),
        refused,
        "a stat error other than not-found is a read failure the operator can retry",
    );
}

#[tokio::test]
async fn review_adopt_of_a_folder_holding_only_a_file_of_a_non_utf8_name_answers_500() {
    let (pipeline, storage, dir) = music_harness().await;
    let garbled = music_folder(&dir, "Garbled (2019)");
    fs::create_dir_all(&garbled).expect("mkdir album");
    fs::write(
        garbled.join(OsStr::from_bytes(b"01 - \xff\xfe.flac")),
        media_files::bare_flac(),
    )
    .expect("write a file whose name is not UTF-8");

    let refused = refused_adopt(
        pipeline,
        &storage,
        MediaType::Music,
        &garbled,
        &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
    )
    .await;

    assert_eq!(
        RefusedAdopt::unread(&garbled, super::super::review::REVIEW_FOLDER_READ_IN_PART),
        refused,
        "a folder that holds a file cider cannot name is not an emptied one",
    );
}

#[tokio::test]
async fn review_adopt_of_an_album_under_an_unmounted_root_answers_500_and_stays_retryable() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let root = dir.path().join("music");
    unmount(&root);

    let refused = refused_adopt(
        pipeline,
        &storage,
        MediaType::Music,
        unit.key_path(),
        &format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}"),
    )
    .await;

    assert_eq!(
        RefusedAdopt::unread(&root, super::super::review::REVIEW_ROOT_UNMOUNTED),
        refused,
        "an album whose disk is unmounted is not gone: the log names the root folder",
    );
}

#[tokio::test]
async fn review_adopt_of_a_folder_read_in_part_adopts_the_files_it_read() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    fs::write(
        Path::new(&unit.key).join(OsStr::from_bytes(b"02 - \xff\xfe.flac")),
        media_files::bare_flac(),
    )
    .expect("write a file whose name is not UTF-8");
    let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
    let row = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;

    pipeline
        .adopt(&row, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect("review adopt");

    assert!(
        storage
            .track_files()
            .by_path(&unit.files[0])
            .await
            .expect("by_path")
            .is_some(),
        "the readable track beside the file cider cannot name is recorded",
    );
}

// A review search never fetches a series or its episodes.
fn searched_series(rows: Option<Vec<SeriesCandidate>>) -> FakeSeriesMetadataProvider {
    let fake = FakeSeriesMetadataProvider::new()
        .with_tvdb_id(
            TmdbId::try_from(SHOW_TMDB).expect("tmdb"),
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        )
        .before_each_call(Arc::new(|call| {
            Box::pin(async move {
                assert!(
                    !matches!(call, SeriesCall::Series),
                    "a review search never fetches a series or its episodes",
                );
            })
        }));
    match rows {
        Some(rows) => fake.with_candidates(rows),
        None => fake.failing(SeriesCall::Search, FakeFailure::RateLimited),
    }
}

fn keyed_show() -> Vec<SeriesCandidate> {
    vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)]
}

fn query(title: &str) -> ReviewQuery {
    ReviewQuery::parse(title).expect("a valid search title")
}

#[tokio::test]
async fn a_music_review_search_asks_for_the_title_under_the_folder_artist_and_tagged_group() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .and(query_param(
            "query",
            format!(
                "rgid:{RELEASE_GROUP_MB} OR (releasegroup:(Otherness) AND \
                     artistname:({MUSIC_ARTIST}))^4 OR releasegroup:(Otherness)"
            ),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 1,
            "offset": 0,
            "release-groups": [{
                "id": RELEASE_GROUP_MB,
                "title": "Otherness",
                "primary-type": "Album",
                "first-release-date": "2020-01-01",
                "artist-credit": [{
                    "name": MUSIC_ARTIST,
                    "joinphrase": "",
                    "artist": { "id": ARTIST_MB, "name": MUSIC_ARTIST }
                }],
                "score": 100
            }]
        })))
        .expect(1)
        .named("the operator's title under the folder artist, with the files' release group")
        .mount(&server)
        .await;
    let (pipeline, storage, dir) = music_harness_with(musicbrainz_at(&server)).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let guess = ParsedGuess::Track {
        artist: MUSIC_ARTIST.to_owned(),
        album: MUSIC_ALBUM.to_owned(),
        album_year: Some(2020),
        track_number: Some(1),
    };
    let item = pending_row(&storage, &unit, ReviewMedia::Music, Some(guess)).await;

    let found = pipeline
        .search(&item, &query("Otherness"))
        .await
        .expect("music search");

    assert_eq!(
        vec![ReviewCandidate {
            id: candidate_ref(&format!("mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}")),
            title: "Otherness".to_owned(),
            artist: Some(MUSIC_ARTIST.to_owned()),
            year: Some(2020),
            poster_url: Some(cover_art(RELEASE_GROUP_MB)),
            release_type: Some("Album".to_owned()),
            score: 1.0,
            why: Some(MatchWhy {
                artist: Some(Agreement::Matches),
                title: Agreement::Matches,
                year: YearAgreement::Unknown,
            }),
        }],
        found.candidates,
        "the search scores the release group against the folder artist and the operator's title",
    );
    server.verify().await;
}

#[tokio::test]
async fn a_music_review_search_of_a_folder_naming_no_artist_is_unsearchable() {
    let (pipeline, storage, dir) = music_harness().await;
    let key = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join("(2014) [FLAC]");
    fs::create_dir_all(&key).expect("mkdir album");
    let flac = key.join("01.flac");
    fs::write(&flac, media_files::bare_flac()).expect("write an untagged flac");
    let unit = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&key),
        files: vec![utf8(&flac)],
    };
    let unparsed = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

    let answer = pipeline.search(&unparsed, &query("Otherness")).await;

    assert!(
        matches!(
            answer,
            Err(ScanReviewError::Unsearchable(
                super::super::review::REVIEW_SEARCH_NO_ARTIST
            ))
        ),
        "a folder that reads as nothing, whose files name no artist, has none to search \
             under: {answer:?}",
    );
}

#[tokio::test]
async fn a_music_review_search_reads_the_folder_again_whatever_the_row_stored() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let stale = ParsedGuess::Track {
        artist: "TIMELESS (2024)".to_owned(),
        album: "Digital Media 01".to_owned(),
        album_year: None,
        track_number: None,
    };
    let mut answers = Vec::new();
    for stored in [None, Some(stale)] {
        let row = pending_row(&storage, &unit, ReviewMedia::Music, stored).await;
        let found = pipeline
            .search(&row, &query(MUSIC_ALBUM))
            .await
            .expect("music search");
        answers.push((
            found.parsed_guess,
            found
                .candidates
                .first()
                .map(|candidate| candidate.id.clone()),
        ));
    }

    let read = (
        Some(ParsedGuess::Track {
            artist: MUSIC_ARTIST.to_owned(),
            album: MUSIC_ALBUM.to_owned(),
            album_year: Some(2020),
            track_number: Some(1),
        }),
        Some(candidate_ref(&format!(
            "mbid:{ARTIST_MB}:{RELEASE_GROUP_MB}"
        ))),
    );
    assert_eq!(
        vec![read.clone(), read],
        answers,
        "a missing or stale stored reading searches under the folder read again",
    );
}

#[tokio::test]
async fn a_review_row_whose_folder_is_gone_reads_empty_without_a_warning() {
    const MARKER: &str = "MARK_review_folder_gone";
    let capture = crate::acquire::shared::test::capture();
    let (pipeline, storage, dir) = music_harness().await;
    let unit = ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&dir.path().join("music").join("Artist").join(MARKER)),
        files: Vec::new(),
    };
    let item = pending_row(&storage, &unit, ReviewMedia::Music, None).await;

    let folders = pipeline.folders(std::slice::from_ref(&item)).await;
    let files = pipeline
        .files(&item)
        .await
        .map(|view| serde_json::to_value(view).expect("a files view serializes"));

    assert_eq!(
        (
            Ok(vec![FolderView::default()]),
            Ok(serde_json::json!({ "files": [], "more": 0 })),
            false,
        ),
        (
            folders.map_err(|err| format!("{err:?}")),
            files.map_err(|err| format!("{err:?}")),
            capture.has_line_with(&[MARKER]),
        ),
        "a gone folder reads as no files on both reads, and neither logs a line naming it",
    );
}

#[tokio::test]
async fn a_movie_review_search_after_its_file_is_gone_answers_the_guess_its_name_reads() {
    let server = MockServer::start().await;
    let (pipeline, storage, dir) = movie_harness(&server).await;
    let unit = stage_movie_unit(&dir);
    let item = pending_row(&storage, &unit, ReviewMedia::Movie, None).await;
    fs::remove_file(&unit.key).expect("the movie file goes");

    let found = pipeline
        .search(&item, &query("Film"))
        .await
        .expect("movie search");

    assert_eq!(
        Some(ParsedGuess::Movie {
            title: "Film".to_owned(),
            year: Some(2020),
        }),
        found.parsed_guess,
        "the row's key still names the movie, so its guess is read from the name",
    );
}

#[tokio::test]
async fn a_series_review_search_asks_for_the_operators_title() {
    let searched = searched_series(Some(keyed_show()));
    let (pipeline, storage, dir) = tv_harness_over(Box::new(searched.clone())).await;
    let unit = stage_show_unit(&dir);
    let item = pending_row(&storage, &unit, ReviewMedia::Series, None).await;

    let found = pipeline
        .search(&item, &query(SHOW_TITLE))
        .await
        .expect("series search");

    assert_eq!(
        (
            vec![SHOW_TITLE.to_owned()],
            vec![ReviewCandidate {
                id: show_candidate(),
                title: SHOW_TITLE.to_owned(),
                artist: None,
                year: Some(2019),
                poster_url: None,
                release_type: None,
                score: 1.0,
                why: Some(MatchWhy {
                    artist: None,
                    title: Agreement::Matches,
                    year: YearAgreement::Unknown,
                }),
            }],
        ),
        (searched.queries(), found.candidates),
        "the series provider is searched for the operator's title and the keyed series scored",
    );
}

#[tokio::test]
async fn a_review_search_the_provider_does_not_answer_is_provider_failed() {
    let (pipeline, storage, dir) = tv_harness_over(Box::new(searched_series(None))).await;
    let unit = stage_show_unit(&dir);
    let item = pending_row(&storage, &unit, ReviewMedia::Series, None).await;

    let answer = pipeline.search(&item, &query(SHOW_TITLE)).await;

    assert!(
        matches!(answer, Err(ScanReviewError::ProviderFailed(_))),
        "an unanswered provider search is a provider failure (502): {answer:?}",
    );
}

#[tokio::test]
async fn a_review_search_of_a_disabled_library_is_unconfigured() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let item = pending_row(&storage, &unit, ReviewMedia::Movie, None).await;

    let answer = pipeline.search(&item, &query("Fight Club")).await;

    assert!(
        matches!(answer, Err(ScanReviewError::Unconfigured(reason)) if reason == cider_api::movie_routes::handlers::MOVIES_DISABLED),
        "a search of a row whose library is off answers its setting (503): {answer:?}",
    );
}

#[tokio::test]
async fn a_review_search_of_each_disabled_library_is_unconfigured() {
    let (pipeline, storage, dir) = bare_pipeline().await;
    let rows = [
        (
            ReviewMedia::Series,
            stage_show_unit(&dir),
            cider_api::series_routes::handlers::SERIES_DISABLED,
        ),
        (
            ReviewMedia::Music,
            stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
            cider_api::music_routes::handlers::MUSIC_DISABLED,
        ),
    ];

    let mut expected = Vec::new();
    let mut answers = Vec::new();
    for (media, unit, disabled) in rows {
        let item = pending_row(&storage, &unit, media, None).await;
        let answer = pipeline.search(&item, &query("Title")).await;
        expected.push((
            media,
            Some(refused(StatusCode::SERVICE_UNAVAILABLE, disabled)),
        ));
        answers.push((media, answer.err().map(refusal_of)));
    }

    assert_eq!(
        expected, answers,
        "a search of a row whose library is off answers its setting (503)",
    );
}

#[tokio::test]
async fn a_review_adopt_of_a_disabled_library_is_unconfigured() {
    let rows = [
        (
            MediaType::Movies,
            format!("tmdb:{MOVIE_TMDB}"),
            cider_api::movie_routes::handlers::MOVIES_DISABLED,
        ),
        (
            MediaType::Tv,
            format!("tvdb:{SHOW_TVDB}"),
            cider_api::series_routes::handlers::SERIES_DISABLED,
        ),
        (
            MediaType::Music,
            music_candidate(RELEASE_GROUP_MB),
            cider_api::music_routes::handlers::MUSIC_DISABLED,
        ),
    ];

    let mut expected: Vec<(MediaType, Result<AdoptionOutcome, Refusal>)> = Vec::new();
    let mut answers = Vec::new();
    for (media, candidate, disabled) in rows {
        let (pipeline, storage, dir) =
            scan_harness(Some(media), Arc::new(NoopLibraryPublisher), |_, _| {
                scan_collaborators(None, None, None)
            })
            .await;
        let unit = match media {
            MediaType::Movies => stage_movie_unit(&dir),
            MediaType::Tv => stage_show_unit(&dir),
            MediaType::Music => stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB),
        };
        let item = review_row(
            &storage,
            media.into(),
            &unit.key,
            stored_listing(&[&candidate]),
            1_000,
        )
        .await;
        let answer = pipeline
            .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
            .await;
        expected.push((
            media,
            Err(refused(StatusCode::SERVICE_UNAVAILABLE, disabled)),
        ));
        answers.push((media, answer.map_err(refusal_of)));
    }

    assert_eq!(
        expected, answers,
        "an Adopt of a row whose library is off answers its setting (503) before it adds \
             anything",
    );
}
