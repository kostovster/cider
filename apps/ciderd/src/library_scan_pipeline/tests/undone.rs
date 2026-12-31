use cider_api::ReviewDecisionView;
use cider_storage::ScanRun;

use super::*;

const ADOPTED_AT: i64 = 1_500;

// A unit the operator adopted from Scan review, and a scan over it.
struct AdoptedUnit {
    pipeline: Arc<CiderScanPipeline>,
    engine: LibraryScanEngine,
    storage: Storage,
    unit: ScanUnit,
    row: i64,
    _dir: TempDir,
}

// Where the unit stands: its row, whether that lists the title adopted before,
// and how many of its files the library records.
#[derive(Debug, PartialEq, Eq)]
struct Standing {
    row: ReviewStatus,
    listed: bool,
    recorded: usize,
}

const WAITS: Standing = Standing {
    row: ReviewStatus::Pending,
    listed: true,
    recorded: 0,
};

const ADOPTED: Standing = Standing {
    row: ReviewStatus::Adopted,
    listed: true,
    recorded: 1,
};

// What a run counted: units adopted, sent to review and seen.
type Counted = (i64, i64, i64);

impl AdoptedUnit {
    async fn album() -> Self {
        Self::album_over(fake_music()).await
    }

    async fn album_over(provider: FakeMusicMetadataProvider) -> Self {
        let harness = music_harness_with(Box::new(provider)).await;
        let unit = stage_album_unit(&harness.2, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);
        Self::adopt(harness, unit, &music_candidate(RELEASE_GROUP_MB)).await
    }

    async fn movie(server: &MockServer) -> Self {
        let harness = movie_harness(server).await;
        let unit = stage_movie_unit(&harness.2);
        Self::adopt(harness, unit, &format!("tmdb:{MOVIE_TMDB}")).await
    }

    async fn adopt(
        (pipeline, storage, dir): (CiderScanPipeline, Storage, TempDir),
        unit: ScanUnit,
        candidate: &str,
    ) -> Self {
        let row = review_row(
            &storage,
            unit.media_type.into(),
            &unit.key,
            stored_listing(&[candidate]),
            1_000,
        )
        .await;
        pipeline
            .adopt(&row, &candidate_ref(candidate), Timestamp::now())
            .await
            .expect("the first Adopt");
        storage
            .scan_review_items()
            .resolve(row.id, ReviewStatus::Adopted, ADOPTED_AT)
            .await
            .expect("the row reads adopted");
        let pipeline = Arc::new(pipeline);
        let engine = LibraryScanEngine::new(
            storage.clone(),
            EventHub::new(),
            ScanLive::default(),
            FolderJudge::default(),
            Arc::<CiderScanPipeline>::clone(&pipeline),
            StopSignal::default(),
        );
        Self {
            pipeline,
            engine,
            storage,
            unit,
            row: row.id,
            _dir: dir,
        }
    }

    // `recorded`: as cider records an operator's delete; one from before it did records nothing.
    async fn delete_artist(&self, recorded: bool) {
        let artists = self.storage.artists();
        let artist = artists
            .by_mb_id(&mbid(ARTIST_MB))
            .await
            .expect("by_mb_id")
            .expect("the Adopt added the artist");
        let _ = if recorded {
            artists.delete_by_operator(artist.id).await
        } else {
            artists.delete(artist.id).await
        }
        .expect("the artist is deleted");
    }

    async fn scan(&self) -> Counted {
        let runs = self.storage.scan_run();
        assert!(runs.try_start(2_000).await.expect("start"), "a scan starts");
        self.engine.scan_tick(2_100).await.expect("the tick");
        let ScanRun {
            confident,
            needs_review,
            total_seen,
            ..
        } = runs.get().await.expect("the run");
        (confident, needs_review, total_seen)
    }

    async fn review_pass(&self) -> Rejudged {
        cider_storage::test_util::forget_scan_judgements(&self.storage).await;
        self.pipeline
            .rejudge_pending_reviews()
            .await
            .expect("the pass runs")
    }

    async fn operator_adopts(&self, candidate: &str) -> ReviewDecisionView {
        adopt_review_item(
            self.storage.clone(),
            Arc::<CiderScanPipeline>::clone(&self.pipeline),
            self.pipeline.decisions.clone(),
            self.row,
            candidate_ref(candidate),
        )
        .await
        .expect("the operator's Adopt")
    }

    async fn standing(&self) -> Standing {
        let title = match self.unit.media_type {
            MediaType::Movies => format!("tmdb:{MOVIE_TMDB}"),
            MediaType::Tv | MediaType::Music => music_candidate(RELEASE_GROUP_MB),
        };
        let mut recorded = 0;
        for file in &self.unit.files {
            let movie = self.storage.movie_files().by_path(file).await;
            let track = self.storage.track_files().by_path(file).await;
            if movie.expect("by_path").is_some() || track.expect("by_path").is_some() {
                recorded += 1;
            }
        }
        Standing {
            row: review_state_of(&self.storage, self.row).await,
            listed: review_candidate_ids(&self.storage, &self.unit)
                .await
                .is_some_and(|ids| ids.contains(&title)),
            recorded,
        }
    }

    async fn rows_waiting(&self) -> u64 {
        self.storage
            .scan_review_items()
            .count_pending()
            .await
            .expect("count")
    }
}

#[tokio::test]
async fn a_scan_puts_a_folder_back_on_review_once_its_artist_is_deleted() {
    for recorded in [true, false] {
        let adopted = AdoptedUnit::album().await;
        adopted.delete_artist(recorded).await;

        let counted = adopted.scan().await;

        assert_eq!(
            ((0, 1, 1), WAITS, false),
            (
                counted,
                adopted.standing().await,
                adopted
                    .storage
                    .artists()
                    .by_mb_id(&mbid(ARTIST_MB))
                    .await
                    .expect("by_mb_id")
                    .is_some(),
            ),
            "the folder waits on Scan review listing the album and nothing is added, with the \
             delete recorded: {recorded}",
        );
    }
}

#[tokio::test]
async fn a_scan_puts_a_folder_back_on_review_once_its_album_is_deleted() {
    for recorded in [true, false] {
        let adopted = AdoptedUnit::album().await;
        let albums = adopted.storage.albums();
        let album = albums
            .by_mb_id(&mbid(RELEASE_GROUP_MB))
            .await
            .expect("by_mb_id")
            .expect("the Adopt added the album");
        let _ = if recorded {
            albums.delete_by_operator(album.id).await
        } else {
            albums.delete(album.id).await
        }
        .expect("the album is deleted");

        let counted = adopted.scan().await;

        assert_eq!(
            ((0, 1, 1), WAITS, true),
            (
                counted,
                adopted.standing().await,
                albums
                    .by_mb_id(&mbid(RELEASE_GROUP_MB))
                    .await
                    .expect("by_mb_id")
                    .is_none(),
            ),
            "the folder waits on Scan review and its album is not added again, with the delete \
             recorded: {recorded}",
        );
    }
}

#[tokio::test]
async fn a_scan_puts_a_movie_back_on_review_once_it_is_deleted() {
    let server = MockServer::start().await;
    let adopted = AdoptedUnit::movie(&server).await;
    let movies = adopted.storage.movies();
    let tmdb_id = TmdbId::try_from(MOVIE_TMDB).expect("tmdb id");
    let movie = movies
        .by_tmdb_id(tmdb_id)
        .await
        .expect("by_tmdb_id")
        .expect("the Adopt added the movie");
    let _ = movies.delete(movie.id).await.expect("the movie is deleted");

    let counted = adopted.scan().await;

    assert_eq!(
        ((0, 1, 1), WAITS, true),
        (
            counted,
            adopted.standing().await,
            movies
                .by_tmdb_id(tmdb_id)
                .await
                .expect("by_tmdb_id")
                .is_none(),
        ),
        "a confident match only leads the list of a movie the operator deleted",
    );
}

#[tokio::test]
async fn a_scan_passes_over_an_adopted_folder_while_the_library_records_one_of_its_files() {
    let adopted = AdoptedUnit::album().await;
    write_flac_numbered(
        &adopted.unit.key_path().join("02 - Left Out.flac"),
        2,
        "Left Out",
        MUSIC_ALBUM,
        RELEASE_GROUP_MB,
    );

    let counted = adopted.scan().await;

    assert_eq!(
        ((0, 0, 1), ADOPTED, 0),
        (
            counted,
            adopted.standing().await,
            adopted.rows_waiting().await
        ),
        "a song the adoption left out opens nothing",
    );
}

#[tokio::test]
async fn the_review_pass_never_adopts_a_folder_whose_adoption_is_undone() {
    let adopted = AdoptedUnit::album().await;
    adopted.delete_artist(false).await;
    adopted.scan().await;

    let pass = adopted.review_pass().await;

    assert_eq!(
        (Rejudged::default(), WAITS),
        (pass, adopted.standing().await),
        "the files prove the album, yet the row is left to the operator",
    );
}

#[tokio::test]
async fn the_review_pass_settles_a_folder_whose_adoption_is_undone_once_it_is_gone() {
    let adopted = AdoptedUnit::album().await;
    adopted.delete_artist(false).await;
    adopted.scan().await;
    fs::remove_dir_all(&adopted.unit.key).expect("the folder goes");

    let pass = adopted.review_pass().await;

    assert_eq!(
        (1, ReviewStatus::Skipped),
        (
            pass.settled,
            review_state_of(&adopted.storage, adopted.row).await
        ),
    );
}

#[tokio::test]
async fn a_second_scan_leaves_a_folder_whose_adoption_is_undone_on_its_one_row() {
    let adopted = AdoptedUnit::album().await;
    adopted.delete_artist(false).await;
    adopted.scan().await;

    let counted = adopted.scan().await;

    assert_eq!(
        ((0, 1, 1), WAITS, 1),
        (
            counted,
            adopted.standing().await,
            adopted.rows_waiting().await
        ),
    );
}

#[tokio::test]
async fn the_operators_adopt_brings_an_undone_adoption_back_for_good() {
    let adopted = AdoptedUnit::album().await;
    adopted.delete_artist(true).await;
    adopted.scan().await;

    let decision = adopted
        .operator_adopts(&music_candidate(RELEASE_GROUP_MB))
        .await;
    let after = adopted.standing().await;
    let counted = adopted.scan().await;

    let ReviewDecisionView::AlbumAdopted(album) = decision else {
        panic!("a music Adopt answers its album: {decision:?}");
    };
    assert_eq!(
        (1, ADOPTED, (0, 0, 1), ADOPTED),
        (album.recorded, after, counted, adopted.standing().await),
        "the Adopt records the song and the next scan passes over the folder",
    );
}

#[tokio::test]
async fn a_folder_whose_adoption_is_undone_waits_on_review_while_the_provider_is_silent() {
    let adopted = AdoptedUnit::album_over(
        fake_music().failing(MusicCall::SearchReleaseGroup, FakeFailure::RateLimited),
    )
    .await;
    adopted.delete_artist(false).await;

    let counted = adopted.scan().await;

    assert_eq!(
        ((0, 0, 0), WAITS),
        (counted, adopted.standing().await),
        "the row is open before the search, whose silence decides nothing",
    );
}
