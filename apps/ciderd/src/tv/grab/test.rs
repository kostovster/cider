use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cider_core::{Episode, GrabTargetKind, QualityTier, Series};
use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
use cider_search::GrabRelease;
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewEpisode, NewGrab, NewSeason, Storage};
use cider_test_support::FakeDownloadClient;
use serde_json::Value;
use tempfile::TempDir;
use url::Url;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::ClientList;
use crate::acquire::test_support::{dialling_cache, quiet_bus};
use crate::tv::test_support::{
    ROKU_PROMETHEUS, SEASON_PACK_TITLE, pack_candidate, seed_great_greek_myths, seed_series,
    seed_span_series,
};

use super::{SeasonCoverage, grab_series_release};

// A season pack grabbed via the MANUAL / ranked-picker path
// (which records only the grab_history row, not per-episode coverage) must
// still fan out the per-episode Grabbed rows through the shared coverage seam,
// or the freeze gate is blind to it and the next RSS tick re-grabs every
// episode of the season.
#[tokio::test]
async fn manual_pack_grab_records_coverage_visible_to_the_freeze_gate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    // The grab_history row a manual pack grab (service.grab) records — no
    // per-episode coverage yet, exactly the pre-fix state.
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-pack".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 1,
            }),
            ..test_util::new_grab("rid-pack", SEASON_PACK_TITLE, at(10_000).as_second())
        })
        .await
        .expect("grab");
    assert!(
        storage
            .episode_history()
            .open_grabbed_episode_ids(1)
            .await
            .expect("open grabbed")
            .is_empty(),
        "pre-fix: the grab exists but no episode coverage, so the freeze gate is blind",
    );

    // The seam the manual grab path now runs: derive coverage from the title,
    // then record it.
    let covered: Vec<i64> = super::release_coverage(&storage, 1, SEASON_PACK_TITLE)
        .await
        .expect("covered")
        .expect("the title names a season")
        .ids();
    assert_eq!(
        episodes.iter().copied().collect::<BTreeSet<i64>>(),
        covered.iter().copied().collect::<BTreeSet<i64>>(),
        "a whole-season pack title covers every episode of that season",
    );
    super::record_series_grab_coverage(&storage, &covered, grab.id, SEASON_PACK_TITLE, at(10_000))
        .await
        .expect("record coverage");

    let open: BTreeSet<i64> = storage
        .episode_history()
        .open_grabbed_episode_ids(1)
        .await
        .expect("open grabbed")
        .into_iter()
        .collect();
    assert_eq!(
        episodes.iter().copied().collect::<BTreeSet<i64>>(),
        open,
        "the manual pack grab is now visible to the freeze gate",
    );
}

#[tokio::test]
async fn a_grab_of_a_release_naming_no_tier_records_its_coverage_with_no_quality() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_series(&storage, 81189, &[1, 2]).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-untiered".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Series,
                id: 1,
            }),
            ..test_util::new_grab(
                "rid-untiered",
                "Breaking.Bad.S03E02.x264-GRP",
                at(10_000).as_second(),
            )
        })
        .await
        .expect("grab");

    for (episode_id, title) in [
        (episodes[0], "Breaking.Bad.S03E01.1080p.WEB-DL.x264-GRP"),
        (episodes[1], "Breaking.Bad.S03E02.x264-GRP"),
    ] {
        super::record_series_grab_coverage(&storage, &[episode_id], grab.id, title, at(10_000))
            .await
            .expect("record coverage");
    }

    let mut recorded = Vec::new();
    for &episode_id in &episodes {
        recorded.extend(
            storage
                .episode_history()
                .by_episode(episode_id)
                .await
                .expect("history")
                .into_iter()
                .map(|row| row.quality),
        );
    }
    assert_eq!(
        vec![Some(QualityTier::WebDl1080p), None],
        recorded,
        "a release naming no tier is recorded with no quality",
    );
}

#[tokio::test]
async fn a_grab_of_a_release_naming_no_tier_announces_quality_null() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_series(&storage, 81189, &[1]).await;
    let series = storage
        .series()
        .by_id(1)
        .await
        .expect("series read")
        .expect("series");
    let episodes = storage
        .episodes()
        .by_series(series.id)
        .await
        .expect("episodes");
    let hook = MockServer::start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&hook)
        .await;
    let subscriber = Subscriber::new(
        "ops",
        SafeWebhookUrl::from_url_trusted(
            Url::parse(&format!("{}/hook", hook.uri())).expect("subscriber url"),
        ),
        None,
        vec!["cider.media.*".to_owned()],
    );
    let (events, dispatcher) =
        EventBus::start(BusConfig::default(), vec![subscriber]).expect("event bus");

    super::announce_episode_grab(
        &events,
        &series,
        3,
        &episodes,
        "Breaking.Bad.S03E01.x264-GRP",
    );
    drop(events);
    dispatcher
        .await
        .expect("the dispatcher drains its deliveries");

    let qualities: Vec<Value> = hook
        .received_requests()
        .await
        .expect("requests recorded")
        .iter()
        .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
        .map(|event| event["data"]["quality"].clone())
        .collect();
    assert_eq!(
        vec![Value::Null],
        qualities,
        "the grab event of a release naming no tier carries quality: null",
    );
}

#[tokio::test]
async fn release_coverage_scopes_a_single_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Season 3 with episodes 1, 2, 3 (seed_series creates season number 3).
    let episodes = seed_series(&storage, 81189, &[1, 2, 3]).await;
    let covered = super::release_coverage(&storage, 1, "Breaking.Bad.S03E02.1080p")
        .await
        .expect("covered")
        .expect("the title names a season");
    assert_eq!(
        (vec![3], vec![episodes[1]]),
        (
            covered.seasons.keys().copied().collect::<Vec<_>>(),
            covered.ids()
        ),
        "an SxxEyy title covers only the named episode",
    );
}

#[tokio::test]
async fn a_manual_span_grab_covers_every_season_it_spans() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let seeded = seed_span_series(&storage, 0).await;

    let covered =
        super::release_coverage(&storage, 1, "Breaking.Bad.S02-S03.1080p.BluRay.x264-GROUP")
            .await
            .expect("covered")
            .expect("the title spans seasons");

    assert_eq!(
        (
            vec![2, 3],
            std::iter::once(seeded.season_two)
                .chain(seeded.season_three)
                .collect::<Vec<_>>()
        ),
        (
            covered.seasons.keys().copied().collect::<Vec<_>>(),
            covered.ids()
        ),
        "a picker grab of an S02-S03 release covers the episodes of seasons 2 and 3, not season 2's alone",
    );
}

#[tokio::test]
async fn a_title_naming_no_season_covers_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_series(&storage, 81189, &[1, 2, 3]).await;

    let covered = super::release_coverage(&storage, 1, "Breaking.Bad.1080p")
        .await
        .expect("covered");

    assert!(covered.is_none(), "a title naming no season covers nothing");
}

#[tokio::test]
async fn an_episode_grab_admits_no_import_tick_until_its_coverage_is_recorded() {
    let SeededSeries {
        storage,
        series,
        episodes,
        _dirs,
    } = seeded_series_rows(1).await;
    let (bus, _disp) = quiet_bus();
    let client = FakeDownloadClient::new();
    let probe = RegistrationProbe::spawn(&storage, &client);

    grab_series_release(
        &storage,
        &bus,
        &dialling_cache(),
        &ClientList::qbittorrent(1, client.clone()),
        &series,
        &GrabRelease::from(&pack_candidate(
            "episode",
            "Series.S01E01.1080p.WEB-DL",
            false,
        )),
        GrabbedBy::Cider,
        at(10_000),
        Some(SeasonCoverage::one(
            1,
            episodes.into_iter().take(1).collect(),
        )),
    )
    .await
    .expect("grab");

    assert!(
        !probe.admitted_before_return().await,
        "no import tick settles between the grab row and its episode coverage",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_season_pack_grab_admits_no_import_tick_until_its_coverage_is_recorded() {
    let SeededSeries {
        storage,
        series,
        episodes,
        _dirs,
    } = seeded_series_rows(2).await;
    let (bus, _disp) = quiet_bus();
    let client = FakeDownloadClient::new();
    let probe = RegistrationProbe::spawn(&storage, &client);

    grab_series_release(
        &storage,
        &bus,
        &dialling_cache(),
        &ClientList::qbittorrent(1, client.clone()),
        &series,
        &GrabRelease::from(&pack_candidate("pack", "Series.S01.1080p.WEB-DL", false)),
        GrabbedBy::Cider,
        at(10_000),
        Some(SeasonCoverage::one(1, episodes)),
    )
    .await
    .expect("grab");

    assert!(
        !probe.admitted_before_return().await,
        "no import tick settles between the pack's grab row and its episode coverage",
    );
    storage.close().await;
}

struct SeededSeries {
    storage: Storage,
    series: Series,
    episodes: Vec<Episode>,
    _dirs: (TempDir, TempDir),
}

async fn seeded_series_rows(count: u16) -> SeededSeries {
    let (storage, series_id, _episode_ids, dirs) = crate::tv::test::seeded_tv(count).await;
    let series = storage
        .series()
        .by_id(series_id)
        .await
        .expect("series lookup")
        .expect("series row");
    let episodes = storage
        .episodes()
        .by_series(series_id)
        .await
        .expect("episode rows");
    SeededSeries {
        storage,
        series,
        episodes,
        _dirs: dirs,
    }
}

// The TV loop's claim reads the grab's per-episode coverage as its scope, so a tick settling in that span judges the grab as covering no episode.
struct RegistrationProbe {
    returned: Arc<AtomicBool>,
    admitted: tokio::task::JoinHandle<bool>,
}

impl RegistrationProbe {
    fn spawn(storage: &Storage, client: &FakeDownloadClient) -> Self {
        let returned = Arc::new(AtomicBool::new(false));
        let (storage, client, grab_returned) =
            (storage.clone(), client.clone(), Arc::clone(&returned));
        let admitted = tokio::spawn(async move {
            loop {
                if grab_returned.load(Ordering::SeqCst) {
                    return false;
                }
                if client.enqueued_count() > 0 && storage.try_settled_grabs().is_some() {
                    return true;
                }
                tokio::task::yield_now().await;
            }
        });
        Self { returned, admitted }
    }

    async fn admitted_before_return(self) -> bool {
        self.returned.store(true, Ordering::SeqCst);
        self.admitted.await.expect("probe task")
    }
}

#[tokio::test]
async fn a_picked_span_release_covers_its_seasons_though_nothing_is_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let seeded = seed_span_series(&storage, 0).await;
    for id in std::iter::once(seeded.season_two).chain(seeded.season_three.iter().copied()) {
        storage
            .episodes()
            .set_monitored(id, false)
            .await
            .expect("unmonitor");
    }

    let pack = super::release_coverage(&storage, 1, SEASON_PACK_TITLE)
        .await
        .expect("pack coverage")
        .expect("the pack names a season")
        .ids();
    let span = super::release_coverage(&storage, 1, "Breaking.Bad.S02-S03.1080p.BluRay.x264-GROUP")
        .await
        .expect("span coverage")
        .expect("the title spans seasons")
        .ids();

    assert_eq!(
        seeded
            .season_three
            .iter()
            .copied()
            .collect::<BTreeSet<i64>>(),
        pack.iter().copied().collect::<BTreeSet<i64>>(),
        "a picked S03 pack covers season 3 though nothing is monitored",
    );
    assert_eq!(
        std::iter::once(seeded.season_two)
            .chain(seeded.season_three.iter().copied())
            .collect::<BTreeSet<i64>>(),
        span.into_iter().collect::<BTreeSet<i64>>(),
        "a picked S02-S03 release covers every episode of seasons 2 and 3 though nothing is monitored, as the S03 pack pick covers season 3",
    );
}

#[tokio::test]
async fn a_picked_complete_series_release_covers_every_regular_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let seeded = seed_span_series(&storage, 0).await;
    let specials = storage
        .seasons()
        .create(&NewSeason {
            series_id: 1,
            number: 0,
            monitored: false,
        })
        .await
        .expect("specials season");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id: 1,
            season_id: specials.id,
            number: 1,
            absolute_number: None,
            title: Some("A Special".to_owned()),
            aired_at: Some(at(1_000)),
            monitored: false,
        })
        .await
        .expect("special episode");
    storage
        .episodes()
        .set_monitored(seeded.season_two, false)
        .await
        .expect("unmonitor");

    let covered = super::release_coverage(
        &storage,
        1,
        "Breaking.Bad.The.Complete.Series.1080p.BluRay.x264-GROUP",
    )
    .await
    .expect("covered")
    .expect("a complete series spans every regular season");

    assert_eq!(
        (
            vec![2, 3],
            std::iter::once(seeded.season_two)
                .chain(seeded.season_three)
                .collect::<Vec<_>>()
        ),
        (
            covered.seasons.keys().copied().collect::<Vec<_>>(),
            covered.ids()
        ),
        "a picked complete series covers every episode of every regular season, monitored or not, and no special",
    );
}

#[tokio::test]
async fn a_pick_covers_the_episode_its_title_names() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_great_greek_myths(&storage, &[]).await;

    let covered = super::release_coverage(&storage, 1, ROKU_PROMETHEUS)
        .await
        .expect("covered")
        .expect("the title names an episode");

    assert_eq!(
        vec![episodes[&(1, 3)]],
        covered.ids(),
        "the picked S01E06 Prometheus covers cider's E03, not E06",
    );
    storage.close().await;
}
