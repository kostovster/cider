use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use cider_core::{
    LanguageCode, MediaType, QualityProfile, QualityTier, ReleaseProtocol, SeriesStatus,
};
use cider_events::EventBus;
use cider_search::{ReleaseView, ReleaseViewParts, ScoreView};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{NewEpisode, NewSeason, NewSeries, SearchCycle, Storage};

use crate::acquire::ClientRouter;
use crate::acquire::test_support::dialling_cache;
use crate::tv::grab::SeriesGrabs;

pub const SERIES_TITLE: &str = "Breaking Bad";
pub const RELEASE_MAGNET: &str = "magnet:?xt=urn:btih:bb03e07deadbeefcafef00dba5eba11feedfaced";
pub const SEASON_PACK_TITLE: &str = "Breaking.Bad.S03.1080p.WEB-DL.x264-FLUX";

// The adapters of a search over `storage` dial the tests' own servers.
pub fn series_grabs<C>(storage: &Storage, events: &EventBus, clients: C) -> SeriesGrabs
where
    C: ClientRouter + 'static,
{
    SeriesGrabs::new(
        storage.clone(),
        dialling_cache(),
        events.clone(),
        Arc::new(clients),
    )
}

pub fn hd_profile() -> QualityProfile {
    test_util::quality_profile(
        "HD",
        MediaType::Tv,
        &[
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ],
        QualityTier::BluRay1080p,
    )
}

pub async fn seed_series(storage: &Storage, tvdb: u32, episodes: &[u16]) -> Vec<i64> {
    seed_series_in(storage, tvdb, episodes, hd_profile(), None).await
}

pub async fn seed_series_in(
    storage: &Storage,
    tvdb: u32,
    episodes: &[u16],
    profile: QualityProfile,
    original_language: Option<LanguageCode>,
) -> Vec<i64> {
    let placement = Placement::seed(storage, &format!("/data/tv-{tvdb}"), profile).await;
    let series = storage
        .series()
        .create(&NewSeries {
            original_language,
            year: Some(2008),
            ..test_util::new_series(tvdb, SERIES_TITLE, placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 3,
            monitored: true,
        })
        .await
        .expect("season");
    let mut episode_ids = Vec::new();
    for &number in episodes {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: Some(number),
                title: Some(format!("Episode {number}")),
                aired_at: Some(at(1_000)),
                monitored: true,
            })
            .await
            .expect("episode");
        episode_ids.push(episode.id);
    }
    episode_ids
}

pub struct SpanSeries {
    pub season_three: Vec<i64>,
    pub season_two: i64,
}

pub async fn seed_span_series(storage: &Storage, cycles: u32) -> SpanSeries {
    let season_three = seed_series(storage, 81189, &[1, 2, 3]).await;
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: 1,
            number: 2,
            monitored: true,
        })
        .await
        .expect("season 2");
    let season_two = storage
        .episodes()
        .create(&NewEpisode {
            series_id: 1,
            season_id: season.id,
            number: 1,
            absolute_number: None,
            title: Some("Season Two Opener".to_owned()),
            aired_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("season 2 episode")
        .id;
    let season_three_id = storage
        .episodes()
        .by_id(season_three[0])
        .await
        .expect("episode read")
        .expect("episode")
        .season_id;
    for _ in 0..cycles {
        storage
            .seasons()
            .note_search_cycle(&[season_three_id], SearchCycle::Empty)
            .await
            .expect("count an empty cycle");
    }
    SpanSeries {
        season_three,
        season_two,
    }
}

pub fn pack_candidate(release_id: &str, title: &str, blocklisted: bool) -> ReleaseView {
    ReleaseView::from_parts(ReleaseViewParts {
        release_id: release_id.to_owned(),
        title: title.to_owned(),
        download_url: RELEASE_MAGNET.to_owned(),
        protocol: ReleaseProtocol::Torrent,
        size_bytes: 1,
        seeders: Some(1),
        leechers: None,
        quality: "web-dl-1080p".to_owned(),
        published_at: 0,
        categories: vec![5040],
        served_by: "primary".to_owned(),
        indexers: vec!["primary".to_owned()],
        score: ScoreView {
            total: 100,
            components: BTreeMap::new(),
        },
        source_signals: None,
        expected_audio_count: None,
        blocklisted,
    })
}

// Great Greek Myths as TMDB numbers it; ROKU and MVGroup number its
// releases otherwise and write the episode title after the number.
const GREAT_GREEK_MYTHS: [(u16, u16, &str); 5] = [
    (1, 3, "Prometheus, The Rebel of Olympus"),
    (1, 4, "Hades, A Reluctant King"),
    (1, 6, "Apollo, Shadow and Light"),
    (1, 11, "Psyche, Beauty and the Beast"),
    (2, 1, "The Apple of Discord"),
];

pub const ROKU_PROMETHEUS: &str =
    "Great.Greek.Myths.2015.S01E06.Prometheus.The.Rebel.of.Olympus.1080p.ROKU.WEB-DL.AAC2.0.H.264";

// Every `GREAT_GREEK_MYTHS` episode, aired, monitored only when `wanted`
// names it; its id by season and number.
pub async fn seed_great_greek_myths(
    storage: &Storage,
    wanted: &[(u16, u16)],
) -> HashMap<(u16, u16), i64> {
    let placement = Placement::seed(storage, "/data/tv-ggm", hd_profile()).await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2015),
            status: SeriesStatus::Ended,
            ..test_util::new_series(318_970, "Great Greek Myths", placement)
        })
        .await
        .expect("series");
    let mut seasons: HashMap<u16, i64> = HashMap::new();
    let mut ids = HashMap::new();
    for (season, number, title) in GREAT_GREEK_MYTHS {
        let monitored = wanted.contains(&(season, number));
        let season_id = if let Some(&id) = seasons.get(&season) {
            id
        } else {
            let id = storage
                .seasons()
                .create(&NewSeason {
                    series_id: series.id,
                    number: season,
                    monitored,
                })
                .await
                .expect("season")
                .id;
            seasons.insert(season, id);
            id
        };
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id,
                number,
                absolute_number: None,
                title: Some(title.to_owned()),
                aired_at: Some(at(1_000)),
                monitored,
            })
            .await
            .expect("episode");
        ids.insert((season, number), episode.id);
    }
    ids
}
