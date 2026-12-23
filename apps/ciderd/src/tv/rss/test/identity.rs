use cider_core::SeriesAlias;
use cider_storage::AliasWrite;

use crate::tv::rss;

use super::*;

// Bounded so each case's own storage pool and mock server stay within the fd limit.
const IDENTITY_CASES_IN_FLIGHT: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LoopTake {
    enqueued: usize,
    covered_every_episode: bool,
}

impl LoopTake {
    const NOTHING: Self = Self {
        enqueued: 0,
        covered_every_episode: false,
    };

    fn is_one_season_pack_grab(self) -> bool {
        self.enqueued == 1 && self.covered_every_episode
    }
}

fn is_pack_shaped(release: &str) -> bool {
    let parsed = cider_parser::parse(release);
    parsed.season.is_some() && parsed.episodes.is_empty()
}

enum Offered {
    ToEveryQuery,
    ToThePackQuery,
}

async fn loop_take(
    title: &str,
    year: Option<u16>,
    original_title: Option<&str>,
    release: &str,
    offered: Offered,
) -> LoopTake {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series_for_release(&storage, title, year, original_title, release).await;
    let indexer = match offered {
        Offered::ToEveryQuery => tv_newznab_mock(release, RELEASE_MAGNET).await,
        Offered::ToThePackQuery => {
            let season = cider_parser::parse(release)
                .season
                .expect("a release offered to the season-pack query names a season");
            season_pack_query_indexer(title, season, release).await
        }
    };
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let mut covered_every_episode = true;
    for episode in episodes {
        covered_every_episode &= 0 < grabbed_rows(&storage, episode).await;
    }
    LoopTake {
        enqueued: client.enqueued_count(),
        covered_every_episode,
    }
}

async fn futures_join_all<F, T>(futures: impl IntoIterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    let mut pinned: Vec<std::pin::Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut results: Vec<Option<T>> = (0..pinned.len()).map(|_slot| None).collect();
    let mut remaining = pinned.len();
    std::future::poll_fn(|cx| {
        for (idx, future) in pinned.iter_mut().enumerate() {
            if results[idx].is_some() {
                continue;
            }
            if let std::task::Poll::Ready(value) = future.as_mut().poll(cx) {
                results[idx] = Some(value);
                remaining -= 1;
            }
        }
        if remaining == 0 {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

async fn loop_takes(
    cases: &[&IdentityCase],
    offered: fn(&IdentityCase) -> Offered,
) -> Vec<LoopTake> {
    let mut takes = Vec::with_capacity(cases.len());
    for batch in cases.chunks(IDENTITY_CASES_IN_FLIGHT) {
        takes.extend(
            futures_join_all(batch.iter().map(|case| {
                loop_take(
                    &case.series,
                    case.year,
                    case.original_title.as_deref(),
                    &case.release,
                    offered(case),
                )
            }))
            .await,
        );
    }
    takes
}

// Both acceptance passes must skip another show and keep scanning: a
// filter that only turned the wrong candidate into "grab nothing" would
// still starve the series whenever another show outranks it.
#[tokio::test]
async fn the_loop_grabs_the_series_episode_when_another_show_outranks_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series_for_release(
        &storage,
        "The Terror",
        Some(2018),
        None,
        "The.Terror.S01E01.720p.WEB-DL.x264-GRP",
    )
    .await;
    let indexer = ranked_tv_indexer(&[
        (
            "Outback Terror The Falconio Murder S01E01 1080p WEB H264-SuckMyNonFict",
            OTHER_MAGNET,
        ),
        ("The.Terror.S01E01.720p.WEB-DL.x264-GRP", RELEASE_MAGNET),
    ])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        Some(RELEASE_MAGNET.to_owned()),
        client.last_enqueued_url(),
        "the series' own episode is grabbed, not the higher-ranked other show",
    );
}

// The season-pack search hands the engine only the first pack-shaped
// release, so a filter applied after that pick would lose the series' own
// pack whenever another show's pack ranks above it.
#[tokio::test]
async fn the_season_pack_pass_grabs_the_series_pack_when_another_shows_pack_outranks_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes = seed_series_for_release(
        &storage,
        "The Terror",
        Some(2018),
        None,
        "The.Terror.S01.720p.WEB-DL.x264-GRP",
    )
    .await;
    let indexer = ranked_season_pack_query_indexer(
        "The Terror",
        1,
        &[
            (
                "Turning Point 9 11 and the War on Terror S01 1080p NF WEBRip DDP",
                OTHER_MAGNET,
            ),
            ("The.Terror.S01.720p.WEB-DL.x264-GRP", RELEASE_MAGNET),
        ],
    )
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let mut grabbed = Vec::new();
    for episode in &episodes {
        grabbed.push(grabbed_rows(&storage, *episode).await);
    }
    assert_eq!(
        (1, Some(RELEASE_MAGNET.to_owned()), vec![1, 1]),
        (client.enqueued_count(), client.last_enqueued_url(), grabbed),
        "one season-pack grab of the series' own pack covering both episodes",
    );
}

async fn give_the_series_an_alias(storage: &Storage, title: &str, year: Option<u16>) {
    let series = storage.series().list_monitored().await.expect("series");
    let write = storage
        .series()
        .set_aliases(
            series[0].id,
            &[SeriesAlias::new(title, year).expect("alias")],
        )
        .await
        .expect("set the alias");
    assert!(
        matches!(write, AliasWrite::Saved { .. }),
        "the alias is stored: {write:?}",
    );
}

// MVGroup names Great Greek Myths' second season by its own title and
// year, which only the operator's alias tells cider is the series.
#[tokio::test]
async fn the_loop_grabs_an_episode_named_by_the_series_alias() {
    const ILIAD: &str = "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD).await;
    give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
    let indexer = ranked_tv_indexer(&[(ILIAD, RELEASE_MAGNET)]).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        Some(RELEASE_MAGNET.to_owned()),
        client.last_enqueued_url(),
        "the release the alias names is grabbed for S02E01",
    );
}

#[tokio::test]
async fn the_season_pack_pass_grabs_a_pack_named_by_the_series_alias() {
    const ILIAD_PACK: &str = "Great.Greek.Myths.The.Iliad.2019.S02.1080p.WEB.x264.AC3.MVGroup.org";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let episodes =
        seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD_PACK).await;
    give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
    let indexer =
        ranked_season_pack_query_indexer("Great Greek Myths", 2, &[(ILIAD_PACK, RELEASE_MAGNET)])
            .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    let mut grabbed = Vec::new();
    for episode in &episodes {
        grabbed.push(grabbed_rows(&storage, *episode).await);
    }
    assert_eq!(
        (1, Some(RELEASE_MAGNET.to_owned()), vec![1, 1]),
        (client.enqueued_count(), client.last_enqueued_url(), grabbed),
        "one grab of the pack the alias names, covering both episodes",
    );
}

#[tokio::test]
async fn the_loop_grabs_no_release_extending_an_alias_or_off_its_year() {
    const ILIAD: &str = "Great.Greek.Myths.The.Iliad.2019.S02E01.The.Apple.of.Discord.1080p.WEB.x264.AC3.MVGroup.org";
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_series_for_release(&storage, "Great Greek Myths", Some(2016), None, ILIAD).await;
    give_the_series_an_alias(&storage, "Great Greek Myths The Iliad", Some(2019)).await;
    let indexer = ranked_tv_indexer(&[
        (
            "Great.Greek.Myths.The.Iliad.Retold.2019.S02E01.1080p.WEB.x264-GRP",
            RELEASE_MAGNET,
        ),
        (
            "Great.Greek.Myths.The.Iliad.2022.S02E01.1080p.WEB.x264-GRP",
            OTHER_MAGNET,
        ),
    ])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        0,
        client.enqueued_count(),
        "a release adding a word to the alias, or three years off its year, is another show",
    );
}

#[tokio::test]
async fn search_missing_does_not_grab_another_show_whose_title_contains_the_series_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    let release = "Outback Terror The Falconio Murder S01E02 1080p WEB H264-SuckMyNonFict";
    seed_series_for_release(&storage, "The Terror", Some(2018), None, release).await;
    let indexer = tv_newznab_mock(release, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();
    let series = storage
        .series()
        .list_monitored()
        .await
        .expect("list_monitored")
        .into_iter()
        .next()
        .expect("the seeded series is derived-monitored");

    rss::search_series_missing_now(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        &series,
        at(10_000),
    )
    .await;

    assert_eq!(
        0,
        client.enqueued_count(),
        "search-missing must not grab another show's episode for The Terror",
    );
}

// The positive half of the identity corpus: every release production
// imported for a series (plus the synthetic legitimate shapes) must still
// be grabbed — a season pack by the season-pack pass as one grab (offered to
// that pass's query alone, so a per-episode grab cannot stand in for it), a
// release naming episodes by the per-episode pass. One naming neither a
// single season nor an episode (a pack of several seasons) is left by both.
#[tokio::test]
async fn every_release_of_the_series_in_the_identity_corpus_is_grabbed() {
    let corpus = identity_corpus();
    let positives: Vec<&IdentityCase> = corpus.iter().filter(|case| case.accept).collect();
    let takes = loop_takes(&positives, |case| {
        if is_pack_shaped(&case.release) {
            Offered::ToThePackQuery
        } else {
            Offered::ToEveryQuery
        }
    })
    .await;

    let missed: Vec<String> = positives
        .iter()
        .zip(takes)
        .filter(|(case, take)| {
            if is_pack_shaped(&case.release) {
                !take.is_one_season_pack_grab()
            } else if cider_parser::parse(&case.release).episodes.is_empty() {
                *take != LoopTake::NOTHING
            } else {
                take.enqueued == 0
            }
        })
        .map(|(case, take)| format!("{} -> {take:?}", case.describe()))
        .collect();
    assert!(
        missed.is_empty(),
        "{} of {} releases of the series were not grabbed:\n{}",
        missed.len(),
        positives.len(),
        missed.join("\n"),
    );
}

// The negative half: releases of other shows (the production wrong-show
// grabs plus synthetic contains / extends / contradicting-qualifier shapes)
// must never be grabbed, by either pass.
#[tokio::test]
async fn no_release_of_another_show_in_the_identity_corpus_is_grabbed() {
    let corpus = identity_corpus();
    let negatives: Vec<&IdentityCase> = corpus.iter().filter(|case| !case.accept).collect();
    let takes = loop_takes(&negatives, |_case| Offered::ToEveryQuery).await;

    let grabbed: Vec<String> = negatives
        .iter()
        .zip(takes)
        .filter(|(_, take)| *take != LoopTake::NOTHING)
        .map(|(case, take)| format!("{} -> {take:?}", case.describe()))
        .collect();
    assert!(
        grabbed.is_empty(),
        "{} of {} releases of another show were grabbed:\n{}",
        grabbed.len(),
        negatives.len(),
        grabbed.join("\n"),
    );
}

#[tokio::test]
async fn an_episode_search_does_not_grab_a_release_of_another_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _disp) = quiet_bus();
    seed_library_for(&storage, "South.Park.S23E01E02.1080p.WEB.h264-GRP").await;
    let other_season = "South.Park.S22E01E02.1080p.WEB.h264-GRP";
    let indexer = per_episode_tv_indexer(&[
        ("S23E01", other_season, RELEASE_MAGNET),
        ("S23E02", other_season, RELEASE_MAGNET),
    ])
    .await;
    seed_indexer(&storage, "primary", &indexer).await;
    let client = FakeDownloadClient::new();

    rss_sync_once(
        series_grabs(
            &storage,
            &bus,
            Arc::new(ClientList::qbittorrent(1, client.clone())),
        ),
        no_throttle(),
        || at(10_000),
    )
    .await;

    assert_eq!(
        0,
        client.enqueued_count(),
        "an S22 release names neither S23 episode, so the per-episode search leaves it",
    );
}

const ROKU_HADES: &str =
    "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264";
const MVGROUP_PSYCHE: &str =
    "Great.Greek.Myths.S02E01.Psyche.Beauty.and.the.Beast.1080p.WEB.x264.AC3.MVGroup.org";

#[tokio::test]
async fn the_loop_grabs_no_release_whose_title_names_another_episode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_great_greek_myths(&storage, &[(1, 3)]).await;

    let metrics = great_greek_myths_tick(&storage, ROKU_HADES).await;

    assert_eq!(
        (0, 0),
        (
            metrics.grabbed,
            grabbed_rows(&storage, episodes[&(1, 3)]).await
        ),
        "ROKU's S01E03 is Hades, cider's E04, so E03 grabs nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_loop_grabs_no_release_whose_title_is_an_episode_of_another_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let episodes = seed_great_greek_myths(&storage, &[(2, 1)]).await;

    let metrics = great_greek_myths_tick(&storage, MVGROUP_PSYCHE).await;

    assert_eq!(
        (0, 0),
        (
            metrics.grabbed,
            grabbed_rows(&storage, episodes[&(2, 1)]).await
        ),
        "MVGroup's S02E01 is Psyche, cider's S01E11, so S02E01 grabs nothing",
    );
    storage.close().await;
}
