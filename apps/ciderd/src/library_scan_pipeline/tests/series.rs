use super::*;

const OTHER_SERIES_TMDB: i64 = 2266;

fn aired_episode(season: u16, number: u16, aired_at: i64) -> EpisodeDetail {
    EpisodeDetail {
        aired_at: Timestamp::from_second(aired_at).ok(),
        ..episode(season, number)
    }
}

struct TmdbShapedSeries {
    rows: Vec<SeriesCandidate>,
    episodes: Vec<EpisodeDetail>,
    resolve: ResolveAnswer,
    crosses: BTreeMap<i64, i64>,
}

#[derive(Clone, Copy)]
enum ResolveAnswer {
    Cross(TvdbId),
    NoCrossRef,
    Fails,
    FailsTerminally,
    FailsWithHostileBody,
}

impl TmdbShapedSeries {
    fn one_row(resolve: ResolveAnswer) -> Self {
        Self {
            rows: vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)],
            episodes: vec![episode(1, 1)],
            resolve,
            crosses: BTreeMap::new(),
        }
    }

    fn fake(self) -> FakeSeriesMetadataProvider {
        let episodes = self.episodes;
        self.rows.iter().filter_map(|row| row.tmdb_id).fold(
            FakeSeriesMetadataProvider::new().with_candidates(self.rows.clone()),
            |fake, tmdb_id| {
                let crossed = self
                    .crosses
                    .get(&i64::from(tmdb_id.get()))
                    .map(|crossed| TvdbId::try_from(*crossed).expect("tvdb"));
                let failure = match self.resolve {
                    ResolveAnswer::Cross(_) | ResolveAnswer::NoCrossRef => None,
                    ResolveAnswer::Fails => Some(FakeFailure::RateLimited),
                    ResolveAnswer::FailsTerminally => {
                        Some(FakeFailure::AuthFailed("tmdb api key rejected".to_owned()))
                    }
                    ResolveAnswer::FailsWithHostileBody => {
                        Some(FakeFailure::Unreachable(hostile_body()))
                    }
                };
                let tvdb = crossed.or(match self.resolve {
                    ResolveAnswer::Cross(tvdb) => Some(tvdb),
                    _ => None,
                });
                match (crossed, failure, tvdb) {
                    (None, Some(failure), _) => fake.failing_resolve(tmdb_id, failure),
                    (_, _, Some(tvdb)) => fake
                        .with_tvdb_id(tmdb_id, tvdb)
                        .with_series(tvdb, show_detail(tvdb))
                        .with_episodes(tvdb, episodes.clone()),
                    (_, _, None) => fake,
                }
            },
        )
    }
}

fn hostile_body() -> String {
    format!(
        "\n\u{1b}[31mFORGED level=INFO msg=owned\r{}",
        "A".repeat(9_000)
    )
}

async fn unmonitor_season(storage: &Storage, series_id: i64, number: u16) {
    let season = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons")
        .into_iter()
        .find(|season| season.number == number)
        .expect("the season exists");
    storage
        .seasons()
        .set_monitored_with_episodes(season.id, false)
        .await
        .expect("unmonitor the season and its episodes");
}

// Confident TV end-to-end: the episode the adopt imported and its
// season are seeded monitored, never the rest of the series.
#[tokio::test]
async fn confident_tv_adopts_the_file_and_seeds_children_monitored() {
    let (pipeline, storage, dir) =
        tv_harness(vec![episode(1, 1), episode(1, 2), episode(2, 1)]).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "a single exact-title candidate is confident",
    );

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the confident series was added by provider id");
    assert!(
        storage
            .episode_files()
            .by_path(mkv.to_str().expect("utf8 path"))
            .await
            .expect("by_path")
            .is_some(),
        "the confident unit's episode file was adopted in place",
    );

    assert_eq!(
        flag_map(&[
            ("S01", true),
            ("S01E01", true),
            ("S01E02", false),
            ("S02", false),
            ("S02E01", false),
        ]),
        monitored_flags(&storage, series.id).await,
        "only the adopted episode and its season are monitored; the gap beside it and the \
             season with nothing on disk stay as the add left them",
    );
}

// A season the scan seeds also takes its episodes that have not aired yet, so
// a series adopted mid-season grabs its listed upcoming episodes. An aired
// gap, an episode with no air date, and an upcoming episode of a season the
// scan imported nothing into all stay unmonitored.
#[tokio::test]
async fn a_seeded_season_also_monitors_its_upcoming_episodes() {
    let (aired, scanned_at, upcoming) = (1_699_000_000, 1_700_000_000, 1_701_000_000);
    let (pipeline, storage, dir) = tv_harness(vec![
        aired_episode(1, 1, aired),
        aired_episode(1, 2, aired),
        aired_episode(1, 3, upcoming),
        episode(1, 4),
        aired_episode(2, 1, upcoming),
    ])
    .await;
    let unit = stage_show_episodes(&dir, &[(1, 1)]);

    pipeline.process(&unit, scanned_at).await.expect("scan");

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the scan added the series");
    assert_eq!(
        flag_map(&[
            ("S01", true),
            ("S01E01", true),
            ("S01E02", false),
            ("S01E03", true),
            ("S01E04", false),
            ("S02", false),
            ("S02E01", false),
        ]),
        monitored_flags(&storage, series.id).await,
        "the seeded season takes its upcoming episode; the aired gap, the undated episode \
             and the other season's upcoming episode stay off",
    );
}

// A TMDB-only instance: the bulk `/search/tv` candidate carries a tmdb
// id and no tvdb cross-reference, so the scan resolves the add key through
// the series provider's TMDB-to-TVDB resolution (as the interactive add
// path does) instead of dropping the candidate before scoring.
#[tokio::test]
async fn a_tmdb_keyed_series_candidate_resolves_its_tvdb_id_and_adopts() {
    let shaped = TmdbShapedSeries {
        episodes: vec![episode(1, 1), episode(1, 2)],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let first = season_dir.join("S01E01 - Title.mkv");
    let second = season_dir.join("S01E02 - Title.mkv");
    fs::write(&first, b"x").expect("write first episode file");
    fs::write(&second, b"x").expect("write second episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&first), utf8(&second)],
    };

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "a tmdb-keyed candidate whose tvdb id resolves is scored like any other",
    );

    storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the resolved tvdb id is the add key the series persisted under");
    for file in [&first, &second] {
        assert!(
            storage
                .episode_files()
                .by_path(file.to_str().expect("utf8 path"))
                .await
                .expect("by_path")
                .is_some(),
            "every leaf file under the confident unit adopted in place: {}",
            file.display(),
        );
    }
    assert_eq!(
        1,
        shaped.calls(SeriesCall::ResolveTvdb),
        "the id resolves once per match unit's candidate, never once per leaf file",
    );
}

// The no-resolution arm: a series candidate's id IS a tvdb id, so a
// candidate no provider can key to one can be neither adopted nor listed for
// review. It is dropped from the verdict (with a logged reason) and its unit
// lands on the review screen as a no-match, never a silent skip.
#[tokio::test]
async fn a_series_candidate_with_no_tvdb_cross_reference_lands_the_unit_on_review() {
    let shaped = TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef).fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::NoMatch,
        verdict,
        "no candidate carries an add key, so the unit matched nothing",
    );
    assert_eq!(
        1,
        shaped.calls(SeriesCall::ResolveTvdb),
        "the seam is consulted before a candidate is given up on",
    );

    let row = storage
        .scan_review_items()
        .by_path(series_dir.to_str().expect("utf8 path"))
        .await
        .expect("by_path")
        .expect("the unit is on the review screen rather than silently skipped");
    assert_eq!(
        "[]", row.candidates,
        "an unadoptable candidate is not offered as a review pick",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .is_none(),
        "nothing is added for a unit whose candidates carry no add key",
    );
}

#[tokio::test]
async fn a_series_carrying_the_folder_numbers_ranks_above_a_slightly_higher_sibling() {
    let shaped = TmdbShapedSeries {
        rows: vec![
            tmdb_row("Station 11", 101),
            tmdb_row("Station 19 Aftermath Special", 102),
        ],
        crosses: BTreeMap::from([(101, 1_101), (102, 1_102)]),
        ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let series_dir = dir.path().join("tv").join("Station 19 (2018)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files: vec![utf8(&mkv)],
    };
    let sibling = cider_metadata::matcher::title_score("Station 19", "Station 11");
    let numbered =
        cider_metadata::matcher::title_score("Station 19", "Station 19 Aftermath Special");
    assert!(
        sibling - cider_metadata::matcher::SIBLING_RANK_PENALTY < numbered && numbered < sibling,
        "the sibling `Station 11` scores {sibling}, above `Station 19 Aftermath Special` at \
             {numbered} by less than the penalty",
    );

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");

    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit is on the review screen");
    let candidates: Vec<serde_json::Value> =
        serde_json::from_str(&row.candidates).expect("the candidates are JSON");
    // Only the order is under test; each candidate's title and score are
    // its row's own.
    let ranked: Vec<&str> = candidates
        .iter()
        .filter_map(|candidate| candidate["id"].as_str())
        .collect();
    assert_eq!(
        (UnitVerdict::NeedsReview, vec!["tvdb:1102", "tvdb:1101"]),
        (verdict, ranked),
        "the series carrying the folder's number ranks above a slightly higher sibling",
    );
}

// The provider-spend invariant: a row that cannot clear the review
// floor can win neither a confident nor a review slot, so it is dropped
// BEFORE its id is resolved and costs no provider call.
#[tokio::test]
async fn a_sub_floor_series_row_is_dropped_before_any_resolve_call() {
    let shaped = TmdbShapedSeries {
        rows: vec![tmdb_row("Zephyr Nonesuch Qux", SHOW_TMDB)],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::NoMatch,
        verdict,
        "a row below the review floor is no candidate at all",
    );
    assert_eq!(
        0,
        shaped.calls(SeriesCall::ResolveTvdb),
        "an unusable row never costs a provider round-trip",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .is_none(),
        "nothing is adopted from a row the floor rejected",
    );
}

// A row carrying no provider id at all (neither tvdb nor tmdb) has
// nothing to resolve: it is dropped without a round-trip and its unit lands
// on the review screen rather than being silently skipped.
#[tokio::test]
async fn a_series_row_with_no_provider_ids_goes_to_review_without_resolving() {
    let idless = SeriesCandidate {
        tmdb_id: None,
        ..tmdb_row(SHOW_TITLE, SHOW_TMDB)
    };
    let shaped = TmdbShapedSeries {
        rows: vec![idless],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::NoMatch,
        verdict,
        "a row with no id carries no add key",
    );
    assert_eq!(
        0,
        shaped.calls(SeriesCall::ResolveTvdb),
        "there is no tmdb id to resolve, so no provider call is made",
    );
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit is on the review screen rather than silently skipped");
    assert_eq!(
        "[]", row.candidates,
        "an unkeyable row is not offered as a review pick",
    );
}

// Failure classification: a provider that does not ANSWER is not a
// provider answering "no cross-reference". The unit is left untouched — no
// review row (which the resume guard would treat as terminal), no verdict —
// and the engine retries it.
#[tokio::test]
async fn a_series_provider_that_does_not_answer_defers_the_unit() {
    let shaped = TmdbShapedSeries::one_row(ResolveAnswer::Fails).fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("a provider outage is not a scan-run failure");
    assert!(
        matches!(verdict, UnitVerdict::Deferred(Deferral::Unanswered(_))),
        "an unanswered id lookup defers the unit instead of deciding it, got {verdict:?}",
    );
    assert!(
        storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .is_none(),
        "no review row is written: it would strand the unit behind the resume guard",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .is_none(),
        "nothing is adopted from a unit that was never decided",
    );
}

// The deferral reason is operator-facing text that reaches three
// places (status view, log field, persisted run error), and an unreachable
// provider hands us up to 8 KiB of raw upstream body. It is neutralized and
// bounded once, where it is built.
#[tokio::test]
async fn a_deferral_reason_is_neutralized_at_construction() {
    let shaped = TmdbShapedSeries::one_row(ResolveAnswer::FailsWithHostileBody).fake();
    let (pipeline, _storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("an unreachable provider defers rather than failing the run");

    let UnitVerdict::Deferred(Deferral::Unanswered(unanswered)) = verdict else {
        panic!("an unreachable CONFIGURED provider defers as unanswered, got {verdict:?}");
    };
    let reason = unanswered.as_str();
    assert!(
        !reason.contains(|c: char| c.is_ascii_control()),
        "no control character survives into a log line or the stored error: {reason:?}",
    );
    assert!(
        reason.starts_with("series metadata provider: "),
        "the reason still names the failing seam: {reason}",
    );
}

// A provider error retrying cannot clear (a rejected key) is NOT a
// deferral: it fails the run so the operator sees it.
// Deferring it would loop silently forever.
#[tokio::test]
async fn a_terminal_provider_error_fails_the_run_instead_of_deferring() {
    let shaped = TmdbShapedSeries::one_row(ResolveAnswer::FailsTerminally).fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let err = pipeline
        .process(&unit, 1_000)
        .await
        .expect_err("a rejected key is not a retryable outage");
    assert!(
        err.to_string().contains("authentication failed"),
        "the failure names what the provider rejected, got {err}",
    );
    assert!(
        storage
            .scan_review_items()
            .by_path(&unit.key)
            .await
            .expect("by_path")
            .is_none(),
        "a failed run leaves no review row behind for the resume guard to latch",
    );
}

// Provider-spend ceiling at unit grain: when a page's rows keep
// collapsing onto one series, the walk stops at the attempt bound instead of
// resolving the whole page looking for a distinct runner-up.
#[tokio::test]
async fn a_page_collapsing_onto_one_series_stops_at_the_resolve_ceiling() {
    const PAGE: usize = 14;

    let mut rows = vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)];
    rows.extend((1..PAGE).map(|n| {
        let tmdb_id = SHOW_TMDB + i64::try_from(n).expect("small page index");
        tmdb_row(&format!("{SHOW_TITLE} {n}"), tmdb_id)
    }));
    let shaped = TmdbShapedSeries {
        rows,
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "one series reached fourteen ways is still one candidate, and it wins",
    );
    assert_eq!(
        super::super::video::MAX_RESOLVE_ATTEMPTS_PER_UNIT,
        shaped.calls(SeriesCall::ResolveTvdb),
        "a 14-row page costs one search plus the attempt ceiling, not 14 lookups",
    );
    storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the winning row was adopted");
}

// The walk stops once it holds enough DISTINCT candidates to decide
// with: the verdict reads the top score and the runner-up margin, and the
// rest only fill the review list.
#[tokio::test]
async fn the_walk_stops_once_enough_distinct_candidates_are_keyed() {
    const PAGE: usize = 8;

    let rows: Vec<SeriesCandidate> = (1..=PAGE)
        .map(|n| {
            let tmdb_id = SHOW_TMDB + i64::try_from(n).expect("small page index");
            tmdb_row(&format!("{SHOW_TITLE} {n}"), tmdb_id)
        })
        .collect();
    let crosses: BTreeMap<i64, i64> = (1..=PAGE)
        .map(|n| {
            let step = i64::try_from(n).expect("small page index");
            (SHOW_TMDB + step, SHOW_TVDB + step)
        })
        .collect();
    let shaped = TmdbShapedSeries {
        rows,
        crosses,
        ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
    }
    .fake();
    let (pipeline, _storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "eight near-tied series are a review, not an auto-adopt",
    );
    assert_eq!(
        super::super::video::KEYED_CANDIDATES_PER_UNIT,
        shaped.calls(SeriesCall::ResolveTvdb),
        "the walk stops at the distinct-candidate target, well short of the page",
    );
}

// Verdict safety of the cap: an auto-adopt is an unattended DB write,
// so the runner-up that demotes a unit to review must survive a run of
// duplicates ahead of it. Counting DISTINCT keyed candidates (not resolved
// rows) is what keeps it reachable.
#[tokio::test]
async fn a_runner_up_behind_collapsed_duplicates_still_demotes_to_review() {
    const DUPLICATES: usize = 6;

    let mut rows: Vec<SeriesCandidate> = (1..=DUPLICATES)
        .map(|n| {
            tmdb_row(
                SHOW_TITLE,
                SHOW_TMDB + i64::try_from(n).expect("small index"),
            )
        })
        .collect();
    rows.push(tmdb_row(SHOW_TITLE, OTHER_SERIES_TMDB));
    let mut crosses: BTreeMap<i64, i64> = (1..=DUPLICATES)
        .map(|n| {
            (
                SHOW_TMDB + i64::try_from(n).expect("small index"),
                SHOW_TVDB,
            )
        })
        .collect();
    crosses.insert(OTHER_SERIES_TMDB, OTHER_SERIES_TVDB);
    let shaped = TmdbShapedSeries {
        rows,
        crosses,
        ..TmdbShapedSeries::one_row(ResolveAnswer::NoCrossRef)
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "two same-titled series is a near-tie the operator decides, not an auto-adopt",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
            .await
            .expect("by_tvdb_id")
            .is_none(),
        "nothing is adopted while the unit is under review",
    );
}

// Collision on a resolved id: two rows keyed to the same series keep
// the better-scoring one, so a weak duplicate cannot cost the unit its
// confident verdict.
#[tokio::test]
async fn a_duplicate_resolved_id_keeps_the_higher_scoring_row() {
    let shaped = TmdbShapedSeries {
        // Weaker row first: "Show Two" clears the review floor but not the
        // confident threshold, so keeping IT would demote the unit.
        rows: vec![tmdb_row("Show Two", 4242), tmdb_row(SHOW_TITLE, SHOW_TMDB)],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("tvdb"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "the exact-title row wins the slot its weaker duplicate opened",
    );
    assert!(
        storage
            .episode_files()
            .by_path(&unit.files[0])
            .await
            .expect("by_path")
            .is_some(),
        "the deduplicated confident unit adopted its file",
    );
}

#[tokio::test]
async fn a_series_listed_only_as_its_sibling_goes_to_review() {
    let shaped = TmdbShapedSeries {
        rows: vec![tmdb_row("Show 2", SHOW_TMDB)],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("the tv unit is processed");
    assert_eq!(
        UnitVerdict::NeedsReview,
        verdict,
        "a folder named `Show` is never adopted as `Show 2`",
    );
    assert!(
        storage
            .series()
            .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"))
            .await
            .expect("the series lookup by tvdb id succeeds")
            .is_none(),
        "nothing is adopted while the unit is under review",
    );
}

#[tokio::test]
async fn a_scene_named_series_folder_is_confident_against_its_title() {
    let shaped = TmdbShapedSeries {
        rows: vec![tmdb_row("Doctor Who", SHOW_TMDB)],
        ..TmdbShapedSeries::one_row(ResolveAnswer::Cross(
            TvdbId::try_from(SHOW_TVDB).expect("SHOW_TVDB is a valid tvdb id"),
        ))
    }
    .fake();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(shaped.clone())).await;
    let season_dir = dir
        .path()
        .join("tv")
        .join("Doctor.Who.2005.1080p.WEB-DL")
        .join("Season 01");
    fs::create_dir_all(&season_dir).expect("the season folder is created");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("the episode file is written");
    let unit = ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&dir.path().join("tv").join("Doctor.Who.2005.1080p.WEB-DL")),
        files: vec![utf8(&mkv)],
    };

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("the tv unit is processed");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "`Doctor.Who.2005.1080p…` reads as `Doctor Who` and matches the provider's `Doctor Who`",
    );
    assert!(
        storage
            .episode_files()
            .by_path(mkv.to_str().expect("the staged path is UTF-8"))
            .await
            .expect("the episode file lookup succeeds")
            .is_some(),
        "the confident unit's file was adopted in place",
    );
}

// The review-adopt executor honors the same monitored-after-files
// invariant as the confident path: an operator-picked candidate adopts the
// unit's files in place and only then flips the derived children monitored.
#[tokio::test]
async fn review_adopt_executor_flips_monitored_only_after_files_land() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");

    let item = review_row(
        &storage,
        ReviewMedia::Series,
        series_dir.to_string_lossy(),
        format!("[{{\"id\":\"tvdb:{SHOW_TVDB}\",\"title\":\"Show\",\"score\":1.0}}]"),
        1_000,
    )
    .await;

    pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect("review adopt");

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the picked series was added by provider id");
    assert!(
        storage
            .episode_files()
            .by_path(mkv.to_str().expect("utf8 path"))
            .await
            .expect("by_path")
            .is_some(),
        "the review-adopted unit's episode file was adopted in place",
    );
    let seasons = storage
        .seasons()
        .by_series(series.id)
        .await
        .expect("seasons");
    assert!(
        !seasons.is_empty() && seasons.iter().all(|season| season.monitored),
        "the adopted season is monitored only after the review adopt lands its file",
    );
}

// A confident series unit none of whose files is recorded goes to review with
// its match, never counted confident and searched again on every rescan. The
// series the adoption added stays, and the adopt, recording no file, seeds
// no flag.
#[tokio::test]
async fn a_confident_series_unit_that_records_no_file_goes_to_review_with_its_match() {
    // The series lists only S01E01, so the S09E09 file matches no episode.
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let unit = stage_show_episodes(&dir, &[(9, 9)]);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("process tv unit");

    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")
        .expect("the unit has a review row");
    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the series the adoption added stays");
    assert_eq!(
        (
            UnitVerdict::NeedsReview,
            ReviewStatus::Pending,
            serde_json::json!([{
                "id": format!("tvdb:{SHOW_TVDB}"),
                "title": SHOW_TITLE,
                "artist": null,
                "year": 2019,
                "poster_url": null,
                "score": 1.0,
                "release_type": null,
                "why": { "artist": null, "title": "matches", "year": "unknown" },
            }]),
            false,
            flag_map(&[("S01", false), ("S01E01", false)]),
            Some((
                "no file in the folder matched an episode of the chosen series".to_owned(),
                format!("tvdb:{SHOW_TVDB}"),
            )),
        ),
        (
            verdict,
            row.state,
            serde_json::from_str::<serde_json::Value>(&row.candidates).expect("candidates json"),
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
            monitored_flags(&storage, series.id).await,
            row.last_refusal
                .map(|refusal| (refusal.message, refusal.candidate_id)),
        ),
        "the unit goes to review with its match and why, and nothing is monitored",
    );
}

// A review Adopt none of whose files matches an episode of the picked series
// is refused with a 422 saying so; the series it added stays.
#[tokio::test]
async fn review_adopt_of_a_series_that_records_no_file_answers_422_naming_why() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let unit = stage_show_episodes(&dir, &[(9, 9)]);
    let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

    let err = pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect_err("an adopt that records no file is refused");

    assert_eq!(
        (
            unprocessable("no file in the folder matched an episode of the chosen series"),
            true,
            false,
        ),
        (
            review_error_response(err).await,
            storage
                .series()
                .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
                .await
                .expect("by_tvdb_id")
                .is_some(),
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
        ),
        "the refused adopt answers 422 with the sentence saying why",
    );
}

// A review Adopt every one of whose files is already recorded for an episode
// of another series is refused with a 422 saying so, never reported adopted.
#[tokio::test]
async fn review_adopt_of_a_series_whose_files_another_series_records_answers_422_naming_why() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let unit = stage_show_unit(&dir);
    let item = series_review_row(&storage, &unit, &[OTHER_SERIES_TVDB, SHOW_TVDB]).await;
    pipeline
        .adopt(
            &item,
            &candidate_ref(&format!("tvdb:{OTHER_SERIES_TVDB}")),
            Timestamp::now(),
        )
        .await
        .expect("the other series adopts the folder's file");

    let err = pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect_err("an adopt of another series' files is refused");

    assert_eq!(
        unprocessable("every file in the folder is already recorded for another episode"),
        review_error_response(err).await,
        "the refused adopt answers 422 with the sentence saying why",
    );
}

fn manual_series_collaborators(
    storage: &Storage,
    provider: Box<dyn SeriesMetadataProviderCore>,
) -> TvCollaborators {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    TvCollaborators::from_parts(
        storage.clone(),
        Arc::from(provider),
        Arc::new(bus),
        cider_search::AdapterCache::default(),
    )
}

async fn add_series_manually(collaborators: &TvCollaborators, storage: &Storage, tvdb_id: i64) {
    use cider_api::{AddSeries, SeasonMonitor, SeriesLibrary, SeriesSource};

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
        .find(|record| record.profile.media_type == MediaType::Tv)
        .expect("the seeded TV profile");
    SeriesLibrary::add(
        collaborators,
        &AddSeries {
            source: SeriesSource::Tvdb(TvdbId::try_from(tvdb_id).expect("tvdb")),
            root_folder_id: root.id,
            quality_profile_id: profile.id,
            monitored: true,
            season_monitor: SeasonMonitor::All,
        },
        Timestamp::now(),
    )
    .await
    .expect("the manual add stores the series");
}

fn confident_series() -> FakeSeriesMetadataProvider {
    confident(vec![episode(1, 1)])
}

// `manual` must be set before the series lookup runs.
fn manual_add_series(
    manual: Arc<OnceLock<(TvCollaborators, Storage)>>,
) -> FakeSeriesMetadataProvider {
    confident_series().before_each_call(Arc::new(move |call| {
        let manual = Arc::clone(&manual);
        Box::pin(async move {
            if call == SeriesCall::Series {
                let (collaborators, storage) = manual
                    .get()
                    .expect("the test hands the double its manual add");
                add_series_manually(collaborators, storage, SHOW_TVDB).await;
            }
        })
    }))
}

// An adoption whose series a manual add stores while the adoption looks it
// up adopts into that series: the collision is not a failure.
#[tokio::test]
async fn an_adoption_takes_the_series_a_manual_add_stored_meanwhile() {
    let handed = Arc::new(OnceLock::new());
    let (pipeline, storage, dir) =
        tv_harness_over(Box::new(manual_add_series(Arc::clone(&handed)))).await;
    let manual = manual_series_collaborators(&storage, Box::new(confident_series()));
    assert!(
        handed.set((manual, storage.clone())).is_ok(),
        "the double's manual add is handed once",
    );
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("an adoption racing a manual add of its series succeeds");

    assert_eq!(
        (UnitVerdict::Confident, 1, true),
        (
            verdict,
            storage
                .series()
                .list(&cider_storage::SeriesFilter::default())
                .await
                .expect("series")
                .len(),
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
        ),
        "the adoption took the series the manual add stored and recorded the unit's file",
    );
}

fn tmdb_keyed_series() -> FakeSeriesMetadataProvider {
    [SHOW_TVDB, OTHER_SERIES_TVDB]
        .into_iter()
        .map(|id| TvdbId::try_from(id).expect("tvdb"))
        .fold(confident_series(), |fake, id| {
            fake.with_series(
                id,
                SeriesDetail {
                    tmdb_id: Some(TmdbId::try_from(SHOW_TMDB).expect("tmdb")),
                    ..show_detail(id)
                },
            )
            .with_episodes(id, vec![episode(1, 1)])
        })
}

async fn tv_harness_with_a_taken_tmdb_id() -> (CiderScanPipeline, Storage, TempDir) {
    let harness = tv_harness_over(Box::new(tmdb_keyed_series())).await;
    let manual = manual_series_collaborators(&harness.1, Box::new(tmdb_keyed_series()));
    add_series_manually(&manual, &harness.1, OTHER_SERIES_TVDB).await;
    harness
}

// A confident series unit whose series cannot be added, because a stored
// series already uses its TMDB id, goes to review with its match instead of
// failing the scan run on every rescan.
#[tokio::test]
async fn a_confident_series_unit_whose_tmdb_id_another_series_uses_goes_to_review() {
    let (pipeline, storage, dir) = tv_harness_with_a_taken_tmdb_id().await;
    let unit = stage_show_unit(&dir);

    let verdict = pipeline
        .process(&unit, 1_000)
        .await
        .expect("a series that cannot be added is a unit outcome, not a run failure");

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
                "id": format!("tvdb:{SHOW_TVDB}"),
                "title": SHOW_TITLE,
                "artist": null,
                "year": 2019,
                "poster_url": null,
                "score": 1.0,
                "release_type": null,
                "why": { "artist": null, "title": "matches", "year": "unknown" },
            }]),
            false,
        ),
        (
            verdict,
            row.state,
            serde_json::from_str::<serde_json::Value>(&row.candidates).expect("candidates json"),
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
        ),
        "the unit goes to review with its match and records nothing",
    );
}

// A review Adopt whose series cannot be added, because a stored series
// already uses its TMDB id, answers 409 naming the conflict.
#[tokio::test]
async fn review_adopt_of_a_series_whose_tmdb_id_another_series_uses_answers_409_naming_why() {
    use cider_api::ScanReviewExecutor as _;

    let (pipeline, storage, dir) = tv_harness_with_a_taken_tmdb_id().await;
    let unit = stage_show_unit(&dir);
    let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

    let err = pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect_err("a series that cannot be added is refused");

    assert_eq!(
        (
            ReviewAnswer {
                status: axum::http::StatusCode::CONFLICT,
                envelope: serde_json::json!({
                    "code": "conflict",
                    "message": "the series could not be added: a stored series already uses one of its ids",
                }),
            },
            false,
        ),
        (
            review_error_response(err).await,
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
        ),
        "the refused adopt answers 409 with the sentence saying why",
    );
}

#[tokio::test]
async fn a_review_adopt_of_a_stored_series_asks_the_provider_nothing() {
    use cider_api::ScanReviewExecutor as _;

    let provider = confident_series();
    let (pipeline, storage, dir) = tv_harness_over(Box::new(provider.clone())).await;
    let manual = manual_series_collaborators(&storage, Box::new(confident_series()));
    add_series_manually(&manual, &storage, SHOW_TVDB).await;
    let unit = stage_show_unit(&dir);
    let item = series_review_row(&storage, &unit, &[SHOW_TVDB]).await;

    pipeline
        .adopt(&item, &show_candidate(), Timestamp::now())
        .await
        .expect("the review Adopt adopts into the stored series");

    assert_eq!(
        ([0, 0], true),
        (
            [SeriesCall::ResolveTvdb, SeriesCall::Series].map(|call| provider.calls(call)),
            records_episode_file(&storage, Path::new(&unit.files[0])).await,
        ),
        "the Adopt recorded the unit's file on the stored series without a provider call",
    );
}

// A rescan that adopts one new episode monitors that episode and its season
// and nothing else: the season the operator unmonitored after the first scan
// keeps its flags, so the acquisition loops never grab its backlog.
#[tokio::test]
async fn a_rescan_adopting_a_new_episode_keeps_the_operators_other_flags() {
    let (pipeline, storage, dir) = tv_harness(vec![
        episode(1, 1),
        episode(1, 2),
        episode(2, 1),
        episode(2, 2),
    ])
    .await;
    let first_scan = stage_show_episodes(&dir, &[(1, 1), (2, 1)]);
    pipeline
        .process(&first_scan, 1_000)
        .await
        .expect("first scan");
    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the first scan added the series");
    unmonitor_season(&storage, series.id, 1).await;

    let rescan = stage_show_episodes(&dir, &[(1, 1), (2, 1), (2, 2)]);
    let verdict = pipeline.process(&rescan, 2_000).await.expect("rescan");
    assert_eq!(
        UnitVerdict::Confident,
        verdict,
        "the rescan adopts the new episode file",
    );

    assert_eq!(
        flag_map(&[
            ("S01", false),
            ("S01E01", false),
            ("S01E02", false),
            ("S02", true),
            ("S02E01", true),
            ("S02E02", true),
        ]),
        monitored_flags(&storage, series.id).await,
        "only the adopted episode turned on; season 1 kept the operator's flags",
    );
}

// A unit holding a file that matches no episode never latches, so every
// rescan processes it again; its recorded file comes back `SkippedIdentical`,
// imports nothing, and so monitors nothing.
#[tokio::test]
async fn a_rescan_importing_nothing_flips_no_monitored_flag() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1)]).await;
    let unit = stage_show_episodes(&dir, &[(1, 1), (1, 9)]);
    pipeline.process(&unit, 1_000).await.expect("first scan");
    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the first scan added the series");
    storage
        .series()
        .set_series_monitored(series.id, false)
        .await
        .expect("the operator unmonitors the series");
    assert!(
        !pipeline.is_adopted(&unit).await.expect("is_adopted"),
        "S01E09 matches no episode, so the engine hands the unit back on every rescan",
    );

    pipeline.process(&unit, 2_000).await.expect("rescan");

    assert_eq!(
        flag_map(&[("S01", false), ("S01E01", false)]),
        monitored_flags(&storage, series.id).await,
        "re-walking a recorded file imported nothing, so the series stays unmonitored",
    );
}

// An adopt that fails part-way has recorded, and seeded, every file before
// the failure, so the retry, which finds those files recorded, leaves none of
// the episodes it imported, nor their seasons, unmonitored.
#[tokio::test]
async fn an_episode_imported_before_an_adopt_error_is_seeded_on_the_retry() {
    let (pipeline, storage, dir) = tv_harness(vec![episode(1, 1), episode(2, 1)]).await;
    let unit = stage_show_episodes(&dir, &[(1, 1), (2, 1)]);
    let late = unit.files[1].clone();
    fs::remove_file(&late).expect("the second file is not there yet");
    assert!(
        pipeline.process(&unit, 1_000).await.is_err(),
        "the adopt fails on the missing second file after recording the first",
    );
    fs::write(&late, b"x").expect("the second file arrives");

    pipeline.process(&unit, 2_000).await.expect("retry");

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the scan added the series");
    assert_eq!(
        flag_map(&[
            ("S01", true),
            ("S01E01", true),
            ("S02", true),
            ("S02E01", true),
        ]),
        monitored_flags(&storage, series.id).await,
        "both episodes the scan imported, and their seasons, are monitored",
    );
}

#[tokio::test]
async fn a_series_the_scan_adds_is_told_to_open_lists() {
    let library = Arc::new(RecordingLibrary::default());
    let (pipeline, storage, dir) =
        tv_harness_telling(Box::new(confident(vec![episode(1, 1)])), library.clone()).await;
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let season_dir = series_dir.join("Season 01");
    fs::create_dir_all(&season_dir).expect("mkdir season");
    let mkv = season_dir.join("S01E01 - Title.mkv");
    fs::write(&mkv, b"x").expect("write episode file");

    pipeline
        .process(
            &ScanUnit {
                media_type: MediaType::Tv,
                key: utf8(&series_dir),
                files: vec![utf8(&mkv)],
            },
            1_000,
        )
        .await
        .expect("process tv unit");

    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id")
        .expect("the scan added the series");
    assert_eq!(
        vec![added(MediaType::Tv, series.id)],
        library.told(),
        "the series the scan added is told to open lists once",
    );
}
