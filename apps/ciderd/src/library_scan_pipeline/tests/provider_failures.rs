use super::*;

#[derive(Debug, Clone, Copy)]
enum ProviderAnswer {
    Outage,
    Empty,
    Gone,
    Refused,
}

fn provider_failure(answer: ProviderAnswer) -> Option<FakeFailure> {
    match answer {
        ProviderAnswer::Outage => Some(FakeFailure::RateLimited),
        ProviderAnswer::Empty => None,
        ProviderAnswer::Gone => Some(FakeFailure::NotFound),
        ProviderAnswer::Refused => Some(FakeFailure::Malformed(
            "release detail: missing field `media`".to_owned(),
        )),
    }
}

// What a music unit defers with while the provider answers `ProviderAnswer::Outage`.
fn deferred_on_an_outage() -> UnitVerdict {
    UnitVerdict::Deferred(Deferral::Unanswered(
        Unanswered::of(MediaType::Music, MetadataError::RateLimited)
            .expect("a rate limit goes unanswered"),
    ))
}

fn faulty_music(answer: ProviderAnswer, calls: &[MusicCall]) -> FakeMusicMetadataProvider {
    let reads_tracklists = calls.contains(&MusicCall::AlbumTracks);
    let records = music_records(!(reads_tracklists && provider_failure(answer).is_none()))
        .before_each_call(Arc::new(|call| {
            Box::pin(async move { assert_never_searched_or_browsed(call) })
        }));
    match provider_failure(answer) {
        Some(failure) => calls.iter().fold(records, |records, &call| {
            records.failing(call, failure.clone())
        }),
        None => records,
    }
}

fn tracklist_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
    faulty_music(
        answer,
        &[
            MusicCall::AlbumTracks,
            MusicCall::Editions,
            MusicCall::EditionTracks,
        ],
    )
}

fn lookup_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
    faulty_music(answer, &[MusicCall::ReleaseGroup])
}

// A review Adopt whose tracklist fetch fails must not tell the operator that
// no file in the folder matched a track: the files were never compared. It
// answers as the provider failure it is.
#[tokio::test]
async fn review_adopt_with_a_failed_tracklist_fetch_is_not_reported_as_no_file_matched() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) =
        music_harness_with(Box::new(tracklist_music(ProviderAnswer::Outage))).await;
    // The file's tags name exactly the picked album.
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let result = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB).await;

    assert!(
        !matches!(
            result,
            Err(cider_api::ScanReviewError::NoFileMatched { .. })
        ),
        "a provider outage while fetching the tracklist was reported to the operator as \
             'no file in the folder was recorded on the chosen album': {result:?}",
    );
    let response = cider_common::error::CiderError::from(
        result.expect_err("a failed tracklist fetch refuses the adopt"),
    )
    .into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_GATEWAY,
            serde_json::json!({
                "code": "upstream",
                "message": "an upstream service failed",
            }),
        ),
        (status, body),
        "a failed tracklist fetch answers as a provider failure, its detail kept off the wire",
    );
}

// A confident unit whose tracklist fetch fails is retried like any provider
// failure: no review row, and the artist and album the adoption added are
// gone again.
#[tokio::test]
async fn a_confident_unit_whose_tracklist_fetch_fails_is_retried_not_reviewed() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(tracklist_music(ProviderAnswer::Outage))).await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        deferred_on_an_outage(),
        verdict,
        "a failed tracklist fetch defers the unit for a retry, naming the provider's error",
    );
    assert!(
        storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .is_none(),
        "a failed tracklist fetch writes no review row",
    );
    assert_eq!(
        (0, None),
        (
            storage.artists().list().await.expect("artists").len(),
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "the artist and the album the adoption added are removed again",
    );
}

// A confident unit whose album lists no tracks, no release, or a tracklist the
// provider refuses goes to review with its match: a retry would get the same
// answer. The artist and album the adoption added are gone again.
#[tokio::test]
async fn a_confident_unit_whose_album_lists_no_tracks_goes_to_review() {
    for answer in [
        ProviderAnswer::Empty,
        ProviderAnswer::Gone,
        ProviderAnswer::Refused,
    ] {
        let (pipeline, storage, dir) = music_harness_with(Box::new(tracklist_music(answer))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            UnitVerdict::NeedsReview,
            verdict,
            "an album listing no tracks ({answer:?}) sends its unit to review",
        );
        assert!(
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path")
                .is_some(),
            "the unit has a review row ({answer:?})",
        );
        assert_eq!(
            (0, None),
            (
                storage.artists().list().await.expect("artists").len(),
                storage
                    .albums()
                    .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id"),
            ),
            "the artist and the album the adoption added are removed again ({answer:?})",
        );
    }
}

// A review Adopt of an album that lists no tracks is refused with a 422
// saying so, and leaves no album behind.
#[tokio::test]
async fn review_adopt_of_an_album_that_lists_no_tracks_is_422_naming_why() {
    use axum::response::IntoResponse as _;

    for answer in [
        ProviderAnswer::Empty,
        ProviderAnswer::Gone,
        ProviderAnswer::Refused,
    ] {
        let (pipeline, storage, dir) = music_harness_with(Box::new(tracklist_music(answer))).await;
        let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
        let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
            .await
            .expect_err("an album that lists no tracks cannot be adopted");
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
                    "message": "the chosen album lists no tracks",
                }),
            ),
            (status, body),
            "the refused adopt answers 422 with the sentence saying why ({answer:?})",
        );
        assert!(
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id")
                .is_none(),
            "the refused adopt leaves no album behind ({answer:?})",
        );
    }
}

// A confident unit whose album's tracks cannot be written fails the tick as
// the storage failure it is, and the album the adoption added is gone again.
#[tokio::test]
async fn a_confident_unit_whose_tracks_cannot_be_written_fails_the_tick() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    cider_test_support::fault::fail_inserts(&storage, "tracks").await;

    let err = pipeline
        .process(&unit, 1_000)
        .await
        .expect_err("a failed track write fails the tick");

    assert!(
        matches!(err, ScanError::Storage(_)),
        "a failed track write is a storage error, got {err}",
    );
    assert!(
        storage
            .albums()
            .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .is_none(),
        "the album the adoption added is removed again",
    );
}

// A confident unit whose album's tracks cannot be read fails the tick as the
// storage failure it is.
#[tokio::test]
async fn a_confident_unit_whose_tracks_cannot_be_read_fails_the_tick() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    cider_test_support::fault::rename_column(&storage, "tracks", "title", "title_gone").await;

    let err = pipeline
        .process(&unit, 1_000)
        .await
        .expect_err("a failed track read fails the tick");

    assert!(
        matches!(err, ScanError::Storage(_)),
        "a failed track read is a storage error, got {err}",
    );
}

// A review Adopt whose album's tracks cannot be written answers 500: cider's
// own failure, never reported as the provider's.
#[tokio::test]
async fn review_adopt_whose_tracks_cannot_be_written_is_500() {
    use axum::response::IntoResponse as _;
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let candidate = format!("mbid:{ARTIST_MB}:{GAP_RELEASE_GROUP_MB}");
    let item = review_row(
        &storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;
    cider_test_support::fault::fail_inserts(&storage, "tracks").await;

    let err = pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
        .expect_err("a failed track write refuses the adopt");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "code": "internal",
                "message": "internal server error",
            }),
        ),
        (status, body),
        "a failed track write answers as cider's own failure",
    );
}

// A confident unit whose release-group lookup goes unanswered is retried
// like any provider failure: no review row, and no artist or album left.
#[tokio::test]
async fn a_confident_unit_whose_release_group_lookup_goes_unanswered_is_retried() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(lookup_music(ProviderAnswer::Outage))).await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        deferred_on_an_outage(),
        verdict,
        "an unanswered lookup defers the unit for a retry, naming the provider's error",
    );
    assert!(
        storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .is_none(),
        "an unanswered lookup writes no review row",
    );
    assert_eq!(
        (0, None),
        (
            storage.artists().list().await.expect("artists").len(),
            storage
                .albums()
                .by_mb_id(&mbid(GAP_RELEASE_GROUP_MB))
                .await
                .expect("by_mb_id"),
        ),
        "an unanswered lookup leaves no artist and no album",
    );
}

// A review Adopt whose release-group lookup goes unanswered answers 502 with
// the generic text: the provider's detail stays off the wire.
#[tokio::test]
async fn review_adopt_whose_release_group_lookup_goes_unanswered_is_502() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) =
        music_harness_with(Box::new(lookup_music(ProviderAnswer::Outage))).await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);
    let err = adopt_listed(&pipeline, &storage, &unit, GAP_RELEASE_GROUP_MB)
        .await
        .expect_err("an unanswered lookup refuses the adopt");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_GATEWAY,
            serde_json::json!({
                "code": "upstream",
                "message": "an upstream service failed",
            }),
        ),
        (status, body),
        "an unanswered lookup answers as a provider failure",
    );
}

// A confident unit whose release-group lookup the provider refuses the same
// way on every retry goes to review with its match.
#[tokio::test]
async fn a_confident_unit_whose_release_group_lookup_is_refused_goes_to_review() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(lookup_music(ProviderAnswer::Refused))).await;
    let unit = stage_album_unit(&dir, GAP_MUSIC_ALBUM, 2019, GAP_RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "a refused lookup sends the unit to review",
    );
    assert!(
        storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .is_some(),
        "the unit has a review row",
    );
}

// A confident release group the provider no longer knows by id has no album
// to adopt into: the unit goes to review with its match.
#[tokio::test]
async fn a_confident_release_group_the_provider_no_longer_knows_goes_to_review() {
    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, VANISHED_MUSIC_ALBUM, 2018, VANISHED_RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "a release group the provider no longer knows goes to review",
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
        serde_json::json!([{
            "id": format!("mbid:{ARTIST_MB}:{VANISHED_RELEASE_GROUP_MB}"),
            "title": VANISHED_MUSIC_ALBUM,
            "artist": MUSIC_ARTIST,
            "year": 2018,
            "poster_url": cover_art(VANISHED_RELEASE_GROUP_MB),
            "score": 1.0,
            "release_type": "Album",
            "why": { "artist": "matches", "title": "matches", "year": "matches" },
        }]),
        candidates,
        "the review row carries the confident match with its score",
    );
}

// A review Adopt of a release group the provider no longer knows by id is
// refused with a 400 saying so.
#[tokio::test]
async fn review_adopt_of_a_release_group_the_provider_no_longer_knows_is_400_naming_why() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) = music_harness().await;
    let unit = stage_album_unit(&dir, VANISHED_MUSIC_ALBUM, 2018, VANISHED_RELEASE_GROUP_MB);
    let err = adopt_listed(&pipeline, &storage, &unit, VANISHED_RELEASE_GROUP_MB)
        .await
        .expect_err("an unknown release group cannot be adopted");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({
                "code": "bad_request",
                "message": "the picked release group could not be resolved to an album of this artist",
            }),
        ),
        (status, body),
        "the refused adopt answers 400 with the sentence saying why",
    );
    assert!(
        storage.artists().list().await.expect("artists").is_empty(),
        "the refused adopt leaves no artist it added behind",
    );
}

fn artist_music(answer: ProviderAnswer) -> FakeMusicMetadataProvider {
    faulty_music(answer, &[MusicCall::Artist])
}

// A confident unit whose artist lookup the provider does not answer (a rate
// limit or an outage) is retried on a later tick: it is deferred, adds
// nothing and writes no review row.
#[tokio::test]
async fn a_confident_unit_whose_artist_lookup_goes_unanswered_is_retried() {
    let (pipeline, storage, dir) =
        music_harness_with(Box::new(artist_music(ProviderAnswer::Outage))).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

    let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

    assert_eq!(
        (deferred_on_an_outage(), 0, None),
        (
            verdict,
            storage.artists().list().await.expect("artists").len(),
            storage
                .scan_review_items()
                .by_path(&unit.key)
                .await
                .expect("by_path"),
        ),
        "an unanswered artist lookup defers the unit, adds no artist and writes no review row",
    );
}

// A review Adopt whose artist lookup goes unanswered answers 502 with the
// generic text and adds nothing.
#[tokio::test]
async fn review_adopt_whose_artist_lookup_goes_unanswered_is_502() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) =
        music_harness_with(Box::new(artist_music(ProviderAnswer::Outage))).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let err = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
        .await
        .expect_err("an unanswered artist lookup refuses the adopt");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_GATEWAY,
            serde_json::json!({
                "code": "upstream",
                "message": "an upstream service failed",
            }),
            0,
        ),
        (
            status,
            body,
            storage.artists().list().await.expect("artists").len(),
        ),
        "an unanswered artist lookup answers as a provider failure and adds no artist",
    );
}

// A confident unit whose artist the provider does not know, or refuses the
// same way on every retry, goes to review with its match, adding nothing.
#[tokio::test]
async fn a_confident_unit_whose_artist_the_provider_does_not_know_goes_to_review() {
    for answer in [ProviderAnswer::Gone, ProviderAnswer::Refused] {
        let (pipeline, storage, dir) = music_harness_with(Box::new(artist_music(answer))).await;
        let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

        let verdict = pipeline.process(&unit, 1_000).await.expect("music pass");

        assert_eq!(
            (UnitVerdict::NeedsReview, 0, true),
            (
                verdict,
                storage.artists().list().await.expect("artists").len(),
                storage
                    .scan_review_items()
                    .by_path(&unit.key)
                    .await
                    .expect("by_path")
                    .is_some(),
            ),
            "an artist the provider refuses ({answer:?}) goes to review and adds no artist",
        );
    }
}

// A review Adopt naming an artist the provider does not know is refused with a
// 400 saying so, and adds nothing.
#[tokio::test]
async fn review_adopt_of_an_artist_the_provider_does_not_know_is_400_naming_why() {
    use axum::response::IntoResponse as _;

    let (pipeline, storage, dir) =
        music_harness_with(Box::new(artist_music(ProviderAnswer::Gone))).await;
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
    let err = adopt_listed(&pipeline, &storage, &unit, RELEASE_GROUP_MB)
        .await
        .expect_err("an unknown artist refuses the adopt");
    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("an error envelope");
    assert_eq!(
        (
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({
                "code": "bad_request",
                "message": "the picked artist could not be resolved at the metadata provider",
            }),
            0,
        ),
        (
            status,
            body,
            storage.artists().list().await.expect("artists").len(),
        ),
        "an unknown artist answers 400 with the sentence saying why and adds no artist",
    );
}
