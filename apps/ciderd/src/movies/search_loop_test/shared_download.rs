use std::sync::Arc;

use async_trait::async_trait;
use cider_core::{GrabStatus, GrabTargetKind, LeafWant, MediaType, QualityTier};
use cider_storage::test_util::{self, Placement, TestStorage, at};
use cider_storage::{GrabTarget, NewGrab, NewMovie, Storage};
use cider_test_support::FakeDownloadClient;
use proptest::prelude::*;
use tempfile::TempDir;

use crate::acquire::shared_download::{self, HANDLE, Step, World};
use crate::movies::MovieCollaborators;

use super::{movie_want, removal_collaborators, stage_feature_sized_media};

const MOVIES: usize = 2;

struct SharedFilm {
    storage: Storage,
    collaborators: Arc<MovieCollaborators>,
    client: FakeDownloadClient,
    movies: Vec<i64>,
    _dirs: [TempDir; 3],
}

impl SharedFilm {
    async fn staged() -> Self {
        let library = TempDir::new().expect("library dir");
        let TestStorage { storage, dir } = test_util::storage().await;
        let placement = Placement::seed(
            &storage,
            &library.path().to_string_lossy(),
            test_util::quality_profile(
                "P",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let mut movies = Vec::new();
        for (tmdb, title) in [(603, "Test Movie"), (604, "Test Movie Again")] {
            let movie = storage
                .movies()
                .create(&NewMovie {
                    year: Some(2024),
                    runtime_minutes: Some(120),
                    digital_release_at: Some(at(1_000)),
                    added_at: at(2_000),
                    ..test_util::new_movie(tmdb, title, placement)
                })
                .await
                .expect("movie");
            movies.push(movie.id);
        }
        let downloads = TempDir::new().expect("download dir");
        stage_feature_sized_media(&downloads.path().join("Test.Movie.2024.1080p.WEB-DL.mkv"));
        let client = FakeDownloadClient::new();
        client.add_completed(
            HANDLE,
            "Test.Movie.2024.1080p.WEB-DL",
            downloads.path().to_owned(),
        );
        Self {
            collaborators: removal_collaborators(&storage),
            storage,
            client,
            movies,
            _dirs: [library, dir, downloads],
        }
    }
}

#[async_trait]
impl World for SharedFilm {
    const TITLES: usize = MOVIES;

    fn storage(&self) -> &Storage {
        &self.storage
    }

    fn client(&self) -> &FakeDownloadClient {
        &self.client
    }

    async fn grab(&self, title: usize) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(HANDLE.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: self.movies[title],
                }),
                ..test_util::new_grab("rid-film", "Test.Movie.2024.1080p.WEB-DL", 100)
            })
            .await
            .expect("grab")
            .id
    }

    async fn import_tick(&mut self) {
        super::super::import_completed_with_client(&self.collaborators, 1, &self.client)
            .await
            .expect("import tick");
    }

    async fn delete(&self, title: usize) {
        self.storage
            .movies()
            .delete(self.movies[title])
            .await
            .expect("the delete");
    }

    async fn holds_its_file(&self, title: usize) -> bool {
        !self
            .storage
            .movie_files()
            .by_movie(self.movies[title])
            .await
            .expect("its files")
            .is_empty()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_film_goes_to_one_movie_and_every_other_grab_on_it_fails(
        titles in shared_download::grabbed(MOVIES),
        steps in shared_download::steps(),
    ) {
        shared_download::on_a_runtime(async {
            let mut film = SharedFilm::staged().await;

            let came_to = shared_download::play(&mut film, &titles, &steps).await;

            let mut held = 0_usize;
            for title in 0..MOVIES {
                held += usize::from(film.holds_its_file(title).await);
            }
            assert!(held <= 1, "one film is one movie's: {came_to:?}");
            for ended in came_to
                .iter()
                .filter(|ended| !ended.by_a_step && !ended.title_deleted)
            {
                let want = movie_want(&film.storage, film.movies[ended.title])
                    .await
                    .expect("the movie's want");
                assert!(
                    match ended.grab.status {
                        GrabStatus::Imported => ended.holds_its_file,
                        GrabStatus::Failed => {
                            !ended.holds_its_file && want == Some(LeafWant::File)
                        }
                        GrabStatus::Grabbed => false,
                    },
                    "a grab nothing else ended has its film, or its movie is wanted again: \
                     {ended:?} of {came_to:?}",
                );
            }
        });
    }
}

#[tokio::test]
async fn a_film_kept_for_another_loops_grab_leaves_its_client_once_that_grab_ends() {
    for is_deleted in [false, true] {
        let mut film = SharedFilm::staged().await;
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: 900,
        };

        let on_client =
            shared_download::held_up_by_another_loop(&mut film, 0, (album, is_deleted)).await;

        assert_eq!([true, false], on_client, "its title deleted: {is_deleted}");
    }
}

#[tokio::test]
async fn the_other_movies_grab_fails_in_plain_words_and_costs_it_no_file() {
    let mut film = SharedFilm::staged().await;
    let titles = [0, 1];

    let came_to = shared_download::play(&mut film, &titles, &[Step::ImportTick]).await;

    let barred: Vec<String> = film
        .storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist")
        .into_iter()
        .map(|entry| entry.release_id)
        .collect();
    assert_eq!(
        (
            vec![
                (
                    GrabStatus::Failed,
                    Some(
                        "the download holds one film, and it went to another movie grabbed from \
                         the same download"
                            .to_owned()
                    ),
                    false,
                ),
                (GrabStatus::Imported, None, true),
            ],
            vec!["rid-film".to_owned()],
        ),
        (
            came_to
                .into_iter()
                .map(|ended| (
                    ended.grab.status,
                    ended.grab.failure_reason,
                    ended.holds_its_file
                ))
                .collect::<Vec<_>>(),
            barred,
        ),
        "the newer grab is served, and the older one's next search passes this copy over",
    );
}
