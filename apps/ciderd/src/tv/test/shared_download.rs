use std::sync::Arc;

use async_trait::async_trait;
use cider_core::{EpisodeHistoryKind, GrabStatus, GrabTargetKind, MediaType, QualityTier};
use cider_storage::test_util::{self, Placement, TestStorage, at};
use cider_storage::{
    GrabTarget, NewEpisode, NewEpisodeHistory, NewGrab, NewSeason, NewSeries, Storage,
};
use cider_test_support::FakeDownloadClient;
use proptest::prelude::*;
use tempfile::TempDir;

use crate::acquire::shared_download::{self, HANDLE, World};

use super::super::{TvCollaborators, import_completed_with_client};
use super::quiet_collaborators;

// Two seasons of one series and another series, each with one episode in the
// download. Only the first season's is monitored: the others land by their
// grab's coverage alone.
const EPISODES: [(usize, u16, &str); 3] = [
    (0, 1, "Series.S01E01.1080p.WEB-DL.mkv"),
    (0, 2, "Series.S02E01.1080p.WEB-DL.mkv"),
    (1, 1, "Other.Show.S01E01.1080p.WEB-DL.mkv"),
];

struct SharedPack {
    storage: Storage,
    collaborators: Arc<TvCollaborators>,
    client: FakeDownloadClient,
    series: [i64; 2],
    episodes: Vec<i64>,
    _dirs: [TempDir; 3],
}

impl SharedPack {
    async fn staged() -> Self {
        let library = TempDir::new().expect("library dir");
        let TestStorage { storage, dir } = test_util::storage().await;
        let placement = Placement::seed(
            &storage,
            &library.path().to_string_lossy(),
            test_util::quality_profile(
                "P",
                MediaType::Tv,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            ),
        )
        .await;
        let mut series = Vec::new();
        for (tvdb, title) in [(1, "Series"), (2, "Other Show")] {
            let row = storage
                .series()
                .create(&NewSeries {
                    year: Some(2020),
                    ..test_util::new_series(tvdb, title, placement)
                })
                .await
                .expect("series");
            series.push(row.id);
        }
        let downloads = TempDir::new().expect("download dir");
        let mut episodes = Vec::new();
        for (index, (of, number, file)) in EPISODES.into_iter().enumerate() {
            std::fs::write(downloads.path().join(file), file).expect("the file");
            let season = storage
                .seasons()
                .create(&NewSeason {
                    series_id: series[of],
                    number,
                    monitored: index == 0,
                })
                .await
                .expect("season");
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series[of],
                    season_id: season.id,
                    number: 1,
                    absolute_number: None,
                    title: None,
                    aired_at: Some(at(100)),
                    monitored: index == 0,
                })
                .await
                .expect("episode");
            episodes.push(episode.id);
        }
        let client = FakeDownloadClient::new();
        client.add_completed(HANDLE, "A pack of two shows", downloads.path().to_owned());
        Self {
            collaborators: quiet_collaborators(&storage),
            storage,
            client,
            series: [series[0], series[1]],
            episodes,
            _dirs: [library, dir, downloads],
        }
    }
}

#[async_trait]
impl World for SharedPack {
    const TITLES: usize = EPISODES.len();

    fn storage(&self) -> &Storage {
        &self.storage
    }

    fn client(&self) -> &FakeDownloadClient {
        &self.client
    }

    async fn grab(&self, title: usize) -> i64 {
        let grab = self
            .storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(HANDLE.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Series,
                    id: self.series[EPISODES[title].0],
                }),
                ..test_util::new_grab("rid-pack", "A pack of two shows", 100)
            })
            .await
            .expect("grab");
        self.storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id: self.episodes[title],
                kind: EpisodeHistoryKind::Grabbed,
                release_title: None,
                quality: None,
                error: None,
                grab_id: Some(grab.id),
                created_at: at(100),
            })
            .await
            .expect("coverage");
        grab.id
    }

    async fn import_tick(&mut self) {
        import_completed_with_client(&self.collaborators, 1, &self.client)
            .await
            .expect("import tick");
    }

    async fn delete(&self, title: usize) {
        self.storage
            .series()
            .delete(self.series[EPISODES[title].0])
            .await
            .expect("the delete");
    }

    async fn holds_its_file(&self, title: usize) -> bool {
        !self
            .storage
            .episode_files()
            .for_episode(self.episodes[title])
            .await
            .expect("its files")
            .is_empty()
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_pack_serves_every_grab_on_it_and_leaves_with_the_last(
        titles in shared_download::grabbed(EPISODES.len()),
        steps in shared_download::steps(),
    ) {
        shared_download::on_a_runtime(async {
            let mut pack = SharedPack::staged().await;

            let came_to = shared_download::play(&mut pack, &titles, &steps).await;

            // A series' delete ends the grabs of its other season too.
            for ended in &came_to {
                let series_deleted = pack
                    .storage
                    .series()
                    .by_id(pack.series[EPISODES[ended.title].0])
                    .await
                    .expect("the series reads")
                    .is_none();
                assert!(
                    ended.by_a_step
                        || series_deleted
                        || (ended.grab.status == GrabStatus::Imported && ended.holds_its_file),
                    "a grab nothing else ended has its episode: {ended:?} of {came_to:?}",
                );
            }
        });
    }
}

#[tokio::test]
async fn a_pack_kept_for_another_loops_grab_leaves_its_client_once_that_grab_ends() {
    for is_deleted in [false, true] {
        let mut pack = SharedPack::staged().await;
        let album = GrabTarget {
            kind: GrabTargetKind::Album,
            id: 900,
        };

        let on_client =
            shared_download::held_up_by_another_loop(&mut pack, 0, (album, is_deleted)).await;

        assert_eq!([true, false], on_client, "its title deleted: {is_deleted}");
    }
}
