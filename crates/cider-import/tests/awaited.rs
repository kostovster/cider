#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
// A title deleted or a grab ended while its import waited lands nothing.

use std::collections::BTreeSet;
use std::path::Path;

use cider_core::{EpisodeHistoryKind, GrabTargetKind, MediaType, QualityTier};
use cider_import::tv::{SeriesGrab, TvImportPipeline};
use cider_import::{AdoptionLock, ImportError, ImportPipeline, MatchHint};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    GrabTarget, NewEpisode, NewEpisodeHistory, NewGrab, NewSeason, NewSeasonWithEpisodes, Storage,
};
use cider_test_support::FakeDownloadClient;
use tempfile::TempDir;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const HANDLE: &str = "hash";
const MOVIE_FILE: &str = "Fight.Club.1999.1080p.WEB-DL.x264-FLUX.mkv";
const EPISODE_FILE: &str = "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP.mkv";

struct Library {
    storage: Storage,
    root: TempDir,
    download: TempDir,
    _db: TempDir,
}

impl Library {
    async fn new(file: &str) -> Self {
        let TestStorage { storage, dir } = storage().await;
        let download = TempDir::new().expect("download dir");
        std::fs::write(download.path().join(file), b"the bytes").expect("a finished download");
        Self {
            storage,
            root: TempDir::new().expect("library dir"),
            download,
            _db: dir,
        }
    }

    async fn placement(&self, media: MediaType) -> Placement {
        Placement::on_seeded_profile(&self.storage, media, &self.root.path().to_string_lossy())
            .await
    }

    async fn movie(&self) -> i64 {
        let placement = self.placement(MediaType::Movies).await;
        self.storage
            .movies()
            .create(&test_util::new_movie(550, "Fight Club", placement))
            .await
            .expect("a movie")
            .id
    }

    async fn series(&self) -> (i64, i64) {
        let placement = self.placement(MediaType::Tv).await;
        let series = self
            .storage
            .series()
            .create_with_children(
                &test_util::new_series(81_189, "Breaking Bad", placement),
                &[NewSeasonWithEpisodes {
                    season: NewSeason {
                        series_id: 0,
                        number: 3,
                        monitored: true,
                    },
                    episodes: vec![NewEpisode {
                        series_id: 0,
                        season_id: 0,
                        number: 7,
                        absolute_number: None,
                        title: None,
                        aired_at: Some(at(1)),
                        monitored: true,
                    }],
                }],
            )
            .await
            .expect("a series")
            .id;
        let episodes = self
            .storage
            .episodes()
            .by_series(series)
            .await
            .expect("its episodes");
        (series, episodes[0].id)
    }

    async fn grab(&self, kind: GrabTargetKind, id: i64) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(HANDLE.to_owned()),
                media_target: Some(GrabTarget { kind, id }),
                ..test_util::new_grab("release", "a release", 100)
            })
            .await
            .expect("a grab")
            .id
    }

    fn client(&self) -> FakeDownloadClient {
        FakeDownloadClient::completed(HANDLE, "a release", self.download.path().to_path_buf())
    }

    fn is_empty(&self) -> bool {
        files_under(self.root.path()) == 0
    }
}

fn files_under(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .expect("a readable folder")
        .map(|entry| entry.expect("an entry").path())
        .map(|path| if path.is_dir() { files_under(&path) } else { 1 })
        .sum()
}

// Ends grab `id` on the library's turn, as a request taken back does, while the import asks
// the client where the download is.
fn end_during_queue(
    client: &FakeDownloadClient,
    storage: &Storage,
    adoptions: &AdoptionLock,
    id: i64,
) {
    let (storage, adoptions) = (storage.clone(), adoptions.clone());
    client.during_queue(move || async move {
        let _turn = adoptions.turn().await;
        storage
            .grab_history()
            .fail_by_id(id, "ended", 200)
            .await
            .expect("the grab ends");
    });
}

#[tokio::test]
async fn a_movie_whose_grab_ended_while_its_import_ran_is_not_filed() {
    let library = Library::new(MOVIE_FILE).await;
    let movie = library.movie().await;
    let grab = library.grab(GrabTargetKind::Movie, movie).await;
    let adoptions = AdoptionLock::default();
    let client = library.client();
    end_during_queue(&client, &library.storage, &adoptions, grab);
    let (bus, _disp) = common::quiet_bus();
    let hint = MatchHint {
        movie_id: Some(movie),
        grab_id: Some(grab),
    };

    let imported = ImportPipeline::new(&library.storage, &bus, &[], adoptions)
        .on_download_complete(&client, HANDLE, &hint, at(300))
        .await;

    assert!(
        matches!(imported, Err(ImportError::GrabEnded { id }) if id == grab) && library.is_empty(),
        "{imported:?}",
    );
}

#[tokio::test]
async fn an_episode_whose_grab_ended_while_its_import_ran_is_not_filed() {
    let library = Library::new(EPISODE_FILE).await;
    let (series, episode) = library.series().await;
    let grab = library.grab(GrabTargetKind::Series, series).await;
    library
        .storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id: episode,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab),
            created_at: at(100),
        })
        .await
        .expect("its coverage");
    let adoptions = AdoptionLock::default();
    let client = library.client();
    end_during_queue(&client, &library.storage, &adoptions, grab);
    let (bus, _disp) = common::quiet_bus();
    let claimed = SeriesGrab {
        grab_id: grab,
        series_id: series,
        covered_episode_ids: BTreeSet::from([episode]),
    };

    let imported = TvImportPipeline::new(&library.storage, &bus, &[], adoptions)
        .on_download_complete(&client, HANDLE, Some(&claimed), at(300))
        .await;

    assert!(
        matches!(imported, Err(ImportError::GrabEnded { id }) if id == grab) && library.is_empty(),
        "{imported:?}",
    );
}

#[tokio::test]
async fn a_movie_deleted_while_its_import_waits_for_the_turn_leaves_no_file() {
    let library = Library::new(MOVIE_FILE).await;
    let movie = library.movie().await;
    let adoptions = AdoptionLock::default();
    let (bus, _disp) = common::quiet_bus();
    let pipeline = ImportPipeline::new(&library.storage, &bus, &[], adoptions.clone());
    let source = library.download.path().join(MOVIE_FILE);
    let hint = MatchHint {
        movie_id: Some(movie),
        grab_id: None,
    };

    let turn = adoptions.turn().await;
    let mut import = std::pin::pin!(pipeline.import_file(&source, &hint, &[], at(300)));
    assert!(!common::finishes_unheld(import.as_mut()).await);
    library
        .storage
        .movies()
        .delete(movie)
        .await
        .expect("the movie goes");
    drop(turn);
    let imported = import.await;

    assert!(
        matches!(imported, Err(ImportError::MovieNotFound { id }) if id == movie)
            && library.is_empty(),
        "{imported:?}",
    );
}

#[tokio::test]
async fn a_series_deleted_while_its_import_waits_for_the_turn_leaves_no_file() {
    let library = Library::new(EPISODE_FILE).await;
    let (series, _episode) = library.series().await;
    let adoptions = AdoptionLock::default();
    let (bus, _disp) = common::quiet_bus();
    let pipeline = TvImportPipeline::new(&library.storage, &bus, &[], adoptions.clone());
    let source = library.download.path().join(EPISODE_FILE);

    let turn = adoptions.turn().await;
    let mut import =
        std::pin::pin!(pipeline.import_file(&source, None, QualityTier::Unknown, None, at(300)));
    assert!(!common::finishes_unheld(import.as_mut()).await);
    library
        .storage
        .series()
        .delete(series)
        .await
        .expect("the series goes");
    drop(turn);
    let imported = import.await;

    assert!(
        matches!(imported, Err(ImportError::SeriesNotFound { id }) if id == series)
            && library.is_empty(),
        "{imported:?}",
    );
}
