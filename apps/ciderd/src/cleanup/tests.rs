#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::http::StatusCode;
use cider_api::test_util::AdminApi;
use cider_api::{
    CleanupAccount, CleanupEpisode, CleanupError, CleanupPort as _, CleanupReport, CleanupRunMode,
    ManualCleanupRun, RouterDeps,
};
use cider_common::base_url::BaseUrl;
use cider_common::config::SecretString;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{EpisodeHistoryKind, MediaType, MovieHistoryKind, QualityTier, WatchQuorumRule};
use cider_events::{
    BusConfig, EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher,
    NoopLibraryPublisher, SafeWebhookUrl, Subscriber,
};
use cider_http::error::HttpError;
use cider_http::test_util as http_test_util;
use cider_mediaserver::{PlexClient, PlexConfig, PlexError, PlexSections, PlexWatchKind};
use cider_storage::repo::{ActivityFilter, ActivityKind, ActivityKinds, ActivityMedia};
use cider_storage::test_util::{
    self, Placement, TestStorage, at, storage, store_raw_watch_accounts,
};
use cider_storage::{
    CleanupSettings, CleanupSettingsUpdate, NewEpisode, NewEpisodeHistory, NewMovie,
    NewMovieHistory, NewSeason, NewSeries, Storage, WatchAccount,
};
use jiff::civil::{self, Date, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::{
    CleanupEngine, CleanupPolicy, CleanupSchedule, EligibleKey, MIN_CLEANUP_MARGIN_HOURS,
    MODE_REPORT, PlanError, PlexHistoryEntry, RunFailure, WatchGroup, aborted_report,
    apply_shared_file_guard, duration_until_next, eligible_keys, group_history, report_date,
    report_to_event, resolve_policy, resolve_schedule,
};
use crate::config::PlexBlock;
use crate::library_publisher::test::RecordingLibrary;
use crate::movies::build_plex;
use crate::search_budget::test::freeze_clock;

fn settings_row() -> CleanupSettings {
    CleanupSettings {
        enabled: true,
        report_only: true,
        cadence: "daily".to_owned(),
        schedule_time: "05:00".to_owned(),
        weekday: None,
        margin_hours: 48,
        watch_accounts: watch_accounts(&[(OWNER, "owner"), (FRIEND, "friend"), (OTHER, "other")]),
        watch_quorum_rule: WatchQuorumRule::AtLeastHalf,
        updated_at: None,
    }
}

fn watch_accounts(accounts: &[(i64, &str)]) -> Vec<WatchAccount> {
    accounts
        .iter()
        .map(|&(id, name)| WatchAccount {
            id,
            name: name.to_owned(),
        })
        .collect()
}

#[test]
fn resolve_policy_parses_accounts_and_honours_override() {
    let policy = resolve_policy(&settings_row(), None);
    assert_eq!(BTreeSet::from([OWNER, FRIEND, OTHER]), policy.included);
    assert_eq!(2, policy.required_watchers);
    assert_eq!(48, policy.margin_hours);
    assert!(policy.report_only);
    let executed = resolve_policy(&settings_row(), Some(false));
    assert!(!executed.report_only, "override forces execute mode");
}

#[test]
fn a_stored_zero_margin_still_holds_back_a_just_watched_item() {
    let policy = resolve_policy(
        &CleanupSettings {
            margin_hours: 0,
            ..settings_row()
        },
        None,
    );
    assert_eq!(
        MIN_CLEANUP_MARGIN_HOURS, policy.margin_hours,
        "a row stored before the write boundary floored it must read as the floor",
    );
    // The cutoff `run_once` derives from the resolved margin — what the
    // eligibility decision actually reads.
    let ran_at = 1_000_000_i64;
    let cutoff = ran_at - i64::from(policy.margin_hours) * 3600;
    let groups = group_history(
        &[
            entry(
                Some("fresh"),
                PlexWatchKind::Movie,
                Some(OWNER),
                Some(ran_at),
            ),
            entry(
                Some("fresh"),
                PlexWatchKind::Movie,
                Some(FRIEND),
                Some(ran_at),
            ),
        ],
        &policy.included,
    );
    assert_eq!(
        Vec::<EligibleKey>::new(),
        eligible_keys(&groups, policy.required_watchers, cutoff),
        "the quorum is met, but the margin has not elapsed, so nothing is deletable",
    );
}

#[test]
fn resolve_schedule_reads_daily_and_weekly() {
    let daily = resolve_schedule(&settings_row()).expect("daily");
    assert_eq!(None, daily.weekday);
    let weekly = resolve_schedule(&CleanupSettings {
        cadence: "weekly".to_owned(),
        weekday: Some(6),
        ..settings_row()
    })
    .expect("weekly");
    assert_eq!(Some(Weekday::Sunday), weekly.weekday);
    assert!(
        resolve_schedule(&CleanupSettings {
            cadence: "weekly".to_owned(),
            weekday: None,
            ..settings_row()
        })
        .is_err(),
        "weekly needs a weekday",
    );
}

#[test]
fn the_schedule_time_reads_hours_and_minutes() {
    assert_eq!(
        [
            Some(clock(5, 0)),
            Some(clock(5, 0)),
            Some(clock(5, 7)),
            Some(clock(5, 7)),
            Some(clock(5, 0)),
            None,
            None,
            None,
            None,
        ],
        [
            "05:00", "5:00", "05:7", "5:7", " 05:00 ", "24:00", "05:00:00", "5am", "0500",
        ]
        .map(|time| {
            resolve_schedule(&CleanupSettings {
                schedule_time: time.to_owned(),
                ..settings_row()
            })
            .ok()
            .map(|schedule| schedule.at)
        }),
    );
}

#[test]
fn a_run_is_dated_and_named_by_its_utc_day() {
    assert_eq!(
        [
            ("2026-11-17", "cleanup/2026-11-17"),
            ("2026-11-17", "cleanup/2026-11-17"),
            ("0001-01-01", "cleanup/0001-01-01"),
        ]
        .map(|(date, subject)| (date.to_owned(), subject.to_owned())),
        [
            "2026-11-17T00:00:00Z",
            "2026-11-17T23:59:59.999999999Z",
            "0001-01-01T00:00:00Z",
        ]
        .map(|text| {
            let date = report_date(text.parse().expect("the instant parses"));
            let subject = report_to_event(
                date.clone(),
                MODE_REPORT,
                &aborted_report(Vec::new(), RunFailure::NoAccounts),
            )
            .subject();
            (date, subject)
        }),
    );
}

#[test]
fn duration_until_next_daily_rolls_to_tomorrow_after_the_time() {
    let now = civil::date(2026, 7, 6)
        .at(6, 0, 0, 0)
        .to_zoned(TimeZone::system())
        .expect("now");
    let schedule = CleanupSchedule {
        at: civil::time(5, 0, 0, 0),
        weekday: None,
    };
    // 05:00 already passed today → next fire is 05:00 tomorrow = 23h away.
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &now),
    );
}

#[test]
fn duration_until_next_weekly_targets_the_weekday() {
    // Monday 2026-07-06 06:00; target Wednesday 05:00 → 2 days minus 1h.
    let now = civil::date(2026, 7, 6)
        .at(6, 0, 0, 0)
        .to_zoned(TimeZone::system())
        .expect("now");
    let schedule = CleanupSchedule {
        at: civil::time(5, 0, 0, 0),
        weekday: Some(Weekday::Wednesday),
    };
    assert_eq!(
        Duration::from_hours(47),
        duration_until_next(&schedule, &now),
    );
}

#[test]
fn a_fire_time_the_spring_change_skips_fires_a_day_after_now() {
    let schedule = CleanupSchedule {
        at: clock(3, 30),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(24),
        duration_until_next(&schedule, &sofia(civil::date(2026, 3, 29), 1)),
        "03:30 does not exist on 2026-03-29, so the fire falls back to now and rolls a day",
    );
}

#[test]
fn a_fire_time_the_autumn_change_repeats_fires_a_day_after_now() {
    let schedule = CleanupSchedule {
        at: clock(3, 30),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(24),
        duration_until_next(&schedule, &sofia(civil::date(2026, 10, 25), 1)),
        "03:30 happens twice on 2026-10-25, so the fire falls back to now and rolls a day",
    );
}

#[test]
fn a_daily_fire_moves_24_hours_across_the_spring_change() {
    let schedule = CleanupSchedule {
        at: clock(5, 0),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &sofia(civil::date(2026, 3, 28), 6)),
        "05:00 on 2026-03-28 plus 24 hours is 06:00 the next day, 23 hours after 06:00",
    );
}

#[test]
fn a_daily_fire_moves_24_hours_across_the_autumn_change() {
    let schedule = CleanupSchedule {
        at: clock(5, 0),
        weekday: None,
    };
    assert_eq!(
        Duration::from_hours(23),
        duration_until_next(&schedule, &sofia(civil::date(2026, 10, 24), 6)),
        "05:00 on 2026-10-24 plus 24 hours is 04:00 the next day, 23 hours after 06:00",
    );
}

fn clock(hour: i8, minute: i8) -> Time {
    civil::time(hour, minute, 0, 0)
}

fn sofia(date: Date, hour: i8) -> Zoned {
    date.at(hour, 0, 0, 0)
        .to_zoned(TimeZone::posix(SOFIA_RULE).expect("a POSIX zone rule"))
        .expect("an unambiguous local time")
}

fn entry(
    key: Option<&str>,
    kind: PlexWatchKind,
    account: Option<i64>,
    at: Option<i64>,
) -> PlexHistoryEntry {
    PlexHistoryEntry {
        rating_key: key.map(str::to_owned),
        kind,
        account_id: account,
        viewed_at: at,
    }
}

#[test]
fn group_history_counts_only_included_accounts() {
    let included = BTreeSet::from([1_i64, 2]);
    let entries = vec![
        entry(Some("m1"), PlexWatchKind::Movie, Some(1), Some(100)),
        entry(Some("m1"), PlexWatchKind::Movie, Some(2), Some(900)),
        // Account 3 is not included — its watch never counts.
        entry(Some("m1"), PlexWatchKind::Movie, Some(3), Some(500)),
        // Music/clip rows never enter the map.
        entry(Some("t1"), PlexWatchKind::Other, Some(1), Some(100)),
    ];
    let groups = group_history(&entries, &included);
    assert_eq!(
        BTreeMap::from([(
            "m1".to_owned(),
            WatchGroup {
                kind: Some(PlexWatchKind::Movie),
                last_viewed_by: BTreeMap::from([(1, 100), (2, 900)]),
            },
        )]),
        groups,
        "account 3 excluded, and the music row never enters the map",
    );
    assert_eq!(
        900,
        groups["m1"].last_viewed(),
        "the newest included watch wins"
    );
}

#[test]
fn a_view_in_the_same_second_as_the_presence_start_does_not_count() {
    let groups = group_history(
        &[
            entry(Some("m1"), PlexWatchKind::Movie, Some(1), Some(200)),
            entry(Some("m1"), PlexWatchKind::Movie, Some(2), Some(201)),
        ],
        &BTreeSet::from([1, 2]),
    );
    let watch = &groups["m1"];
    assert_eq!(
        2,
        watch.watchers_since(None),
        "an unbounded presence counts every watcher",
    );
    assert_eq!(
        1,
        watch.watchers_since(Some(200)),
        "only a view strictly after the bound counts",
    );
}

#[test]
fn presence_starts_at_the_latest_deletion_or_grab_driven_import() {
    use super::FileEventKind::{Deleted, Failed, Grabbed, Imported, Upgraded};
    use super::{FileEvent, presence_start};
    let event = |kind, secs| FileEvent { kind, at: secs };
    let cases = [
        ("no history bounds nothing", vec![], None),
        (
            "a grab-driven import with no deletion before it",
            vec![event(Grabbed, 100), event(Imported, 200)],
            Some(200),
        ),
        (
            "a grab in the same second as the import still drives it",
            vec![event(Grabbed, 100), event(Imported, 100)],
            Some(100),
        ),
        (
            "an adoption bounds nothing, and a later grab and upgrade do not make it one",
            vec![
                event(Imported, 100),
                event(Grabbed, 200),
                event(Upgraded, 300),
            ],
            None,
        ),
        (
            "an upgrade continues the presence",
            vec![
                event(Grabbed, 100),
                event(Imported, 200),
                event(Grabbed, 300),
                event(Upgraded, 400),
            ],
            Some(200),
        ),
        (
            "a deletion after the import",
            vec![
                event(Grabbed, 100),
                event(Imported, 200),
                event(Deleted, 300),
            ],
            Some(300),
        ),
        (
            "an adoption after a deletion leaves the bound at the deletion",
            vec![event(Deleted, 300), event(Imported, 400)],
            Some(300),
        ),
        (
            "any earlier grab drives a later import, even one whose grab failed",
            vec![
                event(Grabbed, 100),
                event(Failed, 150),
                event(Imported, 200),
            ],
            Some(200),
        ),
        (
            "rows in no particular order",
            vec![
                event(Imported, 400),
                event(Deleted, 300),
                event(Grabbed, 100),
                event(Imported, 200),
                event(Grabbed, 390),
            ],
            Some(400),
        ),
    ];
    for (case, events, expected) in cases {
        assert_eq!(expected, presence_start(&events), "{case}");
        let newest_first: Vec<FileEvent> = events.iter().rev().copied().collect();
        assert_eq!(
            expected,
            presence_start(&newest_first),
            "{case}, read newest first"
        );
    }
}

#[test]
fn eligible_keys_applies_quorum_and_margin() {
    let included = BTreeSet::from([1_i64, 2]);
    let entries = vec![
        entry(Some("old"), PlexWatchKind::Movie, Some(1), Some(100)),
        entry(Some("old"), PlexWatchKind::Movie, Some(2), Some(200)),
        entry(Some("fresh"), PlexWatchKind::Movie, Some(1), Some(100)),
        entry(Some("fresh"), PlexWatchKind::Movie, Some(2), Some(5_000)),
        entry(Some("solo"), PlexWatchKind::Movie, Some(1), Some(100)),
    ];
    let groups = group_history(&entries, &included);
    let eligible = eligible_keys(&groups, 2, 1_000);
    assert_eq!(
        vec![EligibleKey {
            rating_key: "old",
            kind: PlexWatchKind::Movie,
            watch: &groups["old"],
        }],
        eligible
    );
}

#[test]
fn shared_file_guard_keeps_files_backing_unplanned_episodes() {
    use super::{EpisodePlan, PlannedEpisodeFile};
    let file = |backed: Vec<i64>| PlannedEpisodeFile {
        file_id: 1,
        path: "/x".to_owned(),
        bytes: 1,
        quality: None,
        grab_id: None,
        backed_episodes: backed,
        deletable: true,
    };
    let plan = |episode_id: i64, backed: Vec<i64>| EpisodePlan {
        episode_id,
        series_id: 1,
        series_title: "S".to_owned(),
        season: 1,
        number: 1,
        monitored: true,
        files: vec![file(backed)],
    };
    let mut episodes = vec![plan(1, vec![1, 99]), plan(2, vec![2])];
    apply_shared_file_guard(&mut episodes);
    assert!(!episodes[0].files[0].deletable, "shared file is kept");
    assert!(
        episodes[1].files[0].deletable,
        "exclusive file is deletable"
    );
    let mut episodes = vec![plan(1, vec![1, 99]), plan(99, vec![1, 99])];
    apply_shared_file_guard(&mut episodes);
    assert!(episodes[0].files[0].deletable);
}

const OWNER: i64 = 1;
// Europe/Sofia's rule: +02 in winter, +03 from the last Sunday of March at
// 03:00 to the last Sunday of October at 04:00.
const SOFIA_RULE: &str = "EET-2EEST,M3.5.0/3,M10.5.0/4";
const FRIEND: i64 = 2;
const OTHER: i64 = 3;
const MOVIE_KEY: &str = "101";
const EPISODE_KEY: &str = "201";
const SIBLING_EPISODE_KEY: &str = "202";
const SHOW_KEY: &str = "900";
const MOVIE_TMDB: u32 = 603;
const SHOW_TVDB: u32 = 81_189;
const LONG_AGO: i64 = 1_000_000;
const DAY: i64 = 86_400;
const FIRST_ACQUIRED_DAYS_AGO: i64 = 60;
const FIRST_WATCHED_DAYS_AGO: i64 = 40;
const DELETED_DAYS_AGO: i64 = 30;
const READDED_DAYS_AGO: i64 = 25;
const REACQUIRED_DAYS_AGO: i64 = 20;
const REWATCHED_DAYS_AGO: i64 = 10;

fn plex_for(server: &MockServer) -> PlexClient {
    plex_asked(server, 2)
}

fn plex_asked(server: &MockServer, attempts: u32) -> PlexClient {
    PlexClient::create(
        PlexConfig::new(
            BaseUrl::parse(&server.uri()).expect("uri"),
            SecretString::new("token"),
            PlexSections::default(),
            http_test_util::open_egress(),
        ),
        http_test_util::roomy_bucket(),
        http_test_util::fast_retry(attempts),
    )
    .expect("plex client")
}

fn event_bus() -> Arc<EventBus> {
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    Arc::new(bus)
}

async fn mount_plex(server: &MockServer, history_rows: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/accounts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 3, "Account": [
                { "id": OWNER, "name": "owner" },
                { "id": FRIEND, "name": "friend" },
                { "id": OTHER, "name": "other" }
            ]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/status/sessions/history/all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 6, "totalSize": 6, "Metadata": history_rows }
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{MOVIE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "movie", "title": "The Matrix",
                "Guid": [{ "id": format!("tmdb://{MOVIE_TMDB}") }]
            }]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{EPISODE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "episode", "title": "Pilot",
                "grandparentRatingKey": SHOW_KEY,
                "parentIndex": 1, "index": 1,
                "Guid": [{ "id": "tvdb://5555" }]
            }]}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{SHOW_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "show", "title": "The Show",
                "Guid": [{ "id": format!("tvdb://{SHOW_TVDB}") }]
            }]}
        })))
        .mount(server)
        .await;
}

async fn mount_sibling_episode(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(format!("/library/metadata/{SIBLING_EPISODE_KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Metadata": [{
                "type": "episode", "title": "Second",
                "grandparentRatingKey": SHOW_KEY,
                "parentIndex": 1, "index": 2,
                "Guid": [{ "id": "tvdb://5556" }]
            }]}
        })))
        .mount(server)
        .await;
}

fn watched_by_quorum() -> serde_json::Value {
    serde_json::json!([
        { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": OWNER, "viewedAt": LONG_AGO },
        { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": FRIEND, "viewedAt": LONG_AGO },
        { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
        { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
    ])
}

fn mounted_accounts() -> Vec<CleanupAccount> {
    [(OWNER, "owner"), (FRIEND, "friend"), (OTHER, "other")]
        .into_iter()
        .map(|(id, name)| CleanupAccount {
            id,
            name: name.to_owned(),
        })
        .collect()
}

async fn seed_movie(storage: &Storage, dir: &TempDir) -> (i64, PathBuf) {
    seed_movie_with_file_in(storage, dir, dir).await
}

async fn seed_movie_with_file_in(
    storage: &Storage,
    root: &TempDir,
    file_dir: &TempDir,
) -> (i64, PathBuf) {
    seed_movie_with_file_at(storage, root, file_dir.path().join("matrix.mkv")).await
}

async fn seed_movie_with_file_at(
    storage: &Storage,
    root: &TempDir,
    file_path: PathBuf,
) -> (i64, PathBuf) {
    let movie_id = seed_movie_row(storage, root, 1).await;
    std::fs::create_dir_all(file_path.parent().expect("movie folder")).expect("movie folder");
    std::fs::write(&file_path, b"movie").expect("write movie file");
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            file_path.to_string_lossy().into_owned(),
            5,
            QualityTier::WebDl1080p,
            at(2),
        ))
        .await
        .expect("movie file");
    (movie_id, file_path)
}

async fn seed_movie_row(storage: &Storage, dir: &TempDir, added_at: i64) -> i64 {
    let placement = Placement::seed(
        storage,
        &dir.path().to_string_lossy(),
        test_util::quality_profile(
            "Movies",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            added_at: at(added_at),
            ..test_util::new_movie(MOVIE_TMDB, "The Matrix", placement)
        })
        .await
        .expect("movie");
    movie.id
}

async fn seed_series(storage: &Storage, dir: &TempDir) -> (i64, i64, i64, PathBuf) {
    seed_series_with_file_in(storage, dir, dir).await
}

async fn seed_series_with_file_in(
    storage: &Storage,
    dir: &TempDir,
    file_dir: &TempDir,
) -> (i64, i64, i64, PathBuf) {
    seed_series_with_file_at(storage, dir, file_dir.path().join("s01e01.mkv")).await
}

async fn seed_series_with_file_at(
    storage: &Storage,
    dir: &TempDir,
    file_path: PathBuf,
) -> (i64, i64, i64, PathBuf) {
    // The movie fixture's root is `dir` too; root paths are unique, so this
    // one spells the same folder another way.
    let placement = Placement::seed(
        storage,
        &dir.path().join(".").to_string_lossy(),
        test_util::quality_profile(
            "TV",
            MediaType::Tv,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let series = storage
        .series()
        .create(&NewSeries {
            year: Some(2020),
            ..test_util::new_series(SHOW_TVDB, "The Show", placement)
        })
        .await
        .expect("series");
    let season = storage
        .seasons()
        .create(&NewSeason {
            series_id: series.id,
            number: 1,
            monitored: true,
        })
        .await
        .expect("season");
    let mut ids = Vec::new();
    for number in [1_u16, 2] {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: None,
                title: None,
                aired_at: None,
                monitored: true,
            })
            .await
            .expect("episode");
        ids.push(episode.id);
    }
    std::fs::create_dir_all(file_path.parent().expect("episode folder")).expect("episode folder");
    std::fs::write(&file_path, b"episode").expect("write episode file");
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            file_path.to_string_lossy().into_owned(),
            7,
            Some(QualityTier::WebDl1080p),
            None,
            at(2),
        ))
        .await
        .expect("episode file");
    storage
        .episode_files()
        .attach(file.id, &ids[..1])
        .await
        .expect("attach");
    (series.id, ids[0], ids[1], file_path)
}

fn policy(report_only: bool) -> CleanupPolicy {
    CleanupPolicy {
        report_only,
        required_watchers: 2,
        included: BTreeSet::from([OWNER, FRIEND, OTHER]),
        margin_hours: 48,
    }
}

// Runs once and returns the report the run recorded.
async fn run_once(
    storage: &Storage,
    event_bus: &EventBus,
    library: &dyn LibraryPublisher,
    plex: &PlexClient,
    policy: &CleanupPolicy,
) -> CleanupReport {
    super::run_once(storage, event_bus, library, plex, policy)
        .await
        .expect("the report is saved");
    let recorded = storage.cleanup_runs().recent(1).await.expect("runs");
    serde_json::from_str(&recorded[0].report).expect("a recorded report reads back")
}

#[tokio::test]
async fn report_mode_plans_but_touches_nothing_and_records_a_run() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(1, report.movies.len(), "the report plans the movie");
    assert_eq!(1, report.episodes.len(), "the report plans the episode");
    assert_eq!(3, report.accounts.len(), "the report lists all accounts");
    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "report mode must not delete the movie",
    );
    assert!(movie_path.exists());
    assert!(episode_path.exists());
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(episode.monitored, "report mode must not unmonitor");
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    assert_eq!(1, runs.len(), "the run is recorded");
    assert_eq!("report", runs[0].mode);
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_no_file_of_an_episode_while_another_lies_outside_every_root() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, inside_path) = seed_series(&storage, &dir).await;
    let outside = TempDir::new().expect("outside dir");
    let outside_path = outside.path().join("s01e01.part2.mkv");
    std::fs::write(&outside_path, b"episode").expect("write outside episode file");
    let file = storage
        .episode_files()
        .create(&cider_storage::test_util::episode_file(
            outside_path.to_string_lossy().into_owned(),
            7,
            Some(QualityTier::WebDl1080p),
            None,
            // Imported before the inside file, so the clean reaches it second.
            at(1),
        ))
        .await
        .expect("outside episode file");
    storage
        .episode_files()
        .attach(file.id, &[e1])
        .await
        .expect("attach");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let rows = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("episode files")
        .len();
    assert_eq!(
        (true, true, 2),
        (inside_path.exists(), outside_path.exists(), rows),
        "one episode file outside every tv root refuses the whole clean before any file goes",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_leaves_an_episode_whose_clean_is_refused_as_it_was() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    let (_series, e1, _e2, episode_path) = seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let monitored = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present")
        .monitored;
    let deleted_rows = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == EpisodeHistoryKind::Deleted)
        .count();
    assert_eq!(
        (true, true, 0),
        (monitored, episode_path.exists(), deleted_rows),
        "a refused clean leaves the episode monitored, its file on disk and no deleted row",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_keeps_a_watched_file_outside_every_root_of_its_kind() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    let (movie_id, movie_path) = seed_movie_with_file_in(&storage, &dir, &outside).await;
    let inside_path = dir.path().join("matrix.part2.mkv");
    std::fs::write(&inside_path, b"movie").expect("write inside movie file");
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            inside_path.to_string_lossy().into_owned(),
            5,
            QualityTier::WebDl1080p,
            at(2),
        ))
        .await
        .expect("inside movie file");
    let (_series, e1, _e2, episode_path) = seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let movie_kept = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("by_id")
        .is_some();
    let episode_files = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("episode files")
        .len();
    assert_eq!(
        (true, true, true, 1, true, 0, 0),
        (
            movie_kept,
            movie_path.exists(),
            inside_path.exists(),
            episode_files,
            episode_path.exists(),
            report.movies.len(),
            report.episodes.len(),
        ),
        "a watched movie or episode file outside every root of its kind is refused: \
             no file of the movie goes, the files and their rows stay, and the run reports \
             nothing cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_lists_of_the_movie_it_deletes() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, _movie_path) = seed_movie(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Movies,
            LibraryChangeAction::Removed,
            movie_id
        )],
        library.told(),
        "the deleted movie is reported removed",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_pages_once_of_the_series_it_took_files_from() {
    let TestStorage { storage, dir } = storage().await;
    let (series, ..) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Tv,
            LibraryChangeAction::Changed,
            series
        )],
        library.told(),
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_tells_open_lists_nothing_of_a_refused_delete() {
    let TestStorage { storage, dir } = storage().await;
    let outside = TempDir::new().expect("outside dir");
    seed_movie_with_file_in(&storage, &dir, &outside).await;
    seed_series_with_file_in(&storage, &dir, &outside).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let library = RecordingLibrary::default();

    run_once(
        &storage,
        &event_bus(),
        &library,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        Vec::<LibraryChange>::new(),
        library.told(),
        "a movie or an episode whose delete is refused stays and is reported nowhere",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_deletes_movie_and_cleans_episode() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        None,
        storage.movies().by_id(movie_id).await.expect("by_id"),
        "the watched movie row is deleted",
    );
    assert!(!movie_path.exists(), "the watched movie file is removed");
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("the episode row stays");
    assert!(!episode.monitored, "the watched episode is unmonitored");
    assert!(!episode_path.exists(), "the episode file is removed");
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    assert_eq!(
        vec![Some("removed after watching")],
        trail
            .iter()
            .filter(|row| row.kind == EpisodeHistoryKind::Deleted)
            .map(|row| row.release_title.as_deref())
            .collect::<Vec<_>>(),
        "the deletion is recorded in episode history as a removal after watching",
    );
    let sibling = storage
        .episodes()
        .by_id(e2)
        .await
        .expect("sibling")
        .expect("present");
    assert!(sibling.monitored, "the unwatched sibling stays monitored");
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_the_movie_folder_a_watched_movie_leaves_empty() {
    let TestStorage { storage, dir } = storage().await;
    let folder = dir.path().join("The Matrix (1999)");
    let (_movie_id, movie_path) =
        seed_movie_with_file_at(&storage, &dir, folder.join("matrix.mkv")).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        (false, false, true),
        (movie_path.exists(), folder.exists(), dir.path().is_dir()),
        "the watched movie's file and the folder it emptied go; the movies root stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn execute_mode_removes_the_season_and_series_folders_a_cleaned_episode_leaves_empty() {
    let TestStorage { storage, dir } = storage().await;
    let series_folder = dir.path().join("The Show");
    let (_series, _e1, _e2, episode_path) = seed_series_with_file_at(
        &storage,
        &dir,
        series_folder.join("Season 01").join("s01e01.mkv"),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        (false, false, true),
        (
            episode_path.exists(),
            series_folder.exists(),
            dir.path().is_dir()
        ),
        "the cleaned episode's file and the season and series folders it emptied go; the \
             tv root stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_execute_run_reports_only_the_movies_it_removed() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    std::fs::remove_file(&movie_path).expect("drop the movie file");
    std::fs::create_dir(&movie_path).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "a movie whose files would not delete stays in the library",
    );
    assert!(
        report.movies.is_empty(),
        "the report lists only removed movies, got {:?}",
        report.movies,
    );
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    let persisted: CleanupReport =
        serde_json::from_str(&runs[0].report).expect("the persisted report parses");
    assert!(persisted.movies.is_empty(), "the persisted report agrees");
    storage.close().await;
}

#[tokio::test]
async fn an_execute_run_reports_only_the_episodes_it_cleaned() {
    let TestStorage { storage, dir } = storage().await;
    seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    std::fs::remove_file(&episode_path).expect("drop the episode file");
    std::fs::create_dir(&episode_path).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .len(),
        "an episode whose file would not delete keeps its file row",
    );
    assert!(
        report.episodes.is_empty(),
        "the report lists only cleaned episodes, got {:?}",
        report.episodes,
    );
    assert_eq!(1, report.movies.len(), "the removed movie is still listed");
    assert_eq!(1, report.skipped, "the failed episode counts as skipped");
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    let persisted: CleanupReport =
        serde_json::from_str(&runs[0].report).expect("the persisted report parses");
    assert!(persisted.episodes.is_empty(), "the persisted report agrees");
    assert_eq!(
        1, persisted.skipped,
        "the persisted report counts the failed episode"
    );
    storage.close().await;
}

async fn share_a_file_watched_by_quorum(
    storage: &Storage,
    dir: &TempDir,
    server: &MockServer,
    episodes: [i64; 2],
    imported_at: i64,
) -> std::path::PathBuf {
    let pack_path = dir.path().join("s01e01-e02.mkv");
    std::fs::write(&pack_path, b"pack").expect("write pack");
    let files = storage.episode_files();
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            pack_path.to_string_lossy().into_owned(),
            9,
            None,
            None,
            at(imported_at),
        ))
        .await
        .expect("pack file");
    files.attach(pack.id, &episodes).await.expect("attach");
    mount_plex(
        server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
        ]),
    )
    .await;
    mount_sibling_episode(server).await;
    pack_path
}

async fn assert_shared_file_kept_for(storage: &Storage, episodes: [i64; 2]) {
    for episode_id in episodes {
        assert!(
            !storage
                .episode_files()
                .for_episode(episode_id)
                .await
                .expect("files")
                .is_empty(),
            "episode {episode_id} keeps its file row",
        );
        assert!(
            !storage
                .episode_history()
                .by_episode(episode_id)
                .await
                .expect("history")
                .iter()
                .any(|row| row.kind == EpisodeHistoryKind::Deleted),
            "episode {episode_id} records no deletion",
        );
    }
}

#[tokio::test]
async fn a_sibling_is_not_reported_cleaned_when_their_shared_file_fails_to_delete() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, single) = seed_series(&storage, &dir).await;
    let files = storage.episode_files();
    for file in files.for_episode(e1).await.expect("files") {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear single file");
    }
    std::fs::remove_file(&single).expect("drop the single file");
    let server = MockServer::start().await;
    let pack_path = share_a_file_watched_by_quorum(&storage, &dir, &server, [e1, e2], 3).await;
    std::fs::remove_file(&pack_path).expect("drop the pack");
    std::fs::create_dir(&pack_path).expect("a directory the file delete cannot remove");

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        report.episodes.is_empty(),
        "neither episode sharing the undeleted file is reported cleaned, got {:?}",
        report.episodes,
    );
    assert_eq!(2, report.skipped, "both episodes count as skipped");
    assert_shared_file_kept_for(&storage, [e1, e2]).await;
    storage.close().await;
}

#[tokio::test]
async fn a_failed_episode_keeps_the_file_it_shares_for_the_next_run() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, single) = seed_series(&storage, &dir).await;
    std::fs::remove_file(&single).expect("drop the single file");
    std::fs::create_dir(&single).expect("a directory the file delete cannot remove");
    let server = MockServer::start().await;
    // Imported before the single file, so E01 tries the single file first.
    let pack_path = share_a_file_watched_by_quorum(&storage, &dir, &server, [e1, e2], 1).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        pack_path.exists(),
        "the file shared with the failed E01 stays on disk",
    );
    assert!(
        report.episodes.is_empty(),
        "E02 is kept with the file it shares with E01, got {:?}",
        report.episodes,
    );
    assert_eq!(2, report.skipped, "both episodes count as skipped");
    assert_shared_file_kept_for(&storage, [e1, e2]).await;
    storage.close().await;
}

#[tokio::test]
async fn cleanup_movie_and_episode_deletes_reach_the_activity_timeline() {
    let TestStorage { storage, dir } = storage().await;
    seed_movie(&storage, &dir).await;
    let (series_id, e1, _e2, _episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let deletes = storage
        .activity()
        .page(
            ActivityFilter {
                media: None,
                kinds: ActivityKinds::new(vec![ActivityKind::Deleted]),
            },
            None,
            50,
        )
        .await
        .expect("timeline")
        .items;
    let mut entries = deletes
        .iter()
        .map(|row| (row.media, row.title_id, row.episode_id, row.title.as_str()))
        .collect::<Vec<_>>();
    entries.sort_unstable_by_key(|entry| entry.2);
    assert_eq!(
        vec![
            (Some(ActivityMedia::Movie), None, None, "The Matrix"),
            (
                Some(ActivityMedia::Series),
                Some(series_id),
                Some(e1),
                "The Show"
            ),
        ],
        entries,
        "the movie delete shows from the run report, the episode delete from its history",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failed_episode_history_write_leaves_the_file_row_for_the_next_run() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();
    cider_test_support::fail_inserts(&storage, "episode_history").await;

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !episode_path.exists(),
        "the file leaves the disk before the database writes run",
    );
    assert_eq!(
        1,
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .len(),
        "the row delete rolls back with the failed history write, so the next run sees the file",
    );
    cider_test_support::clear_insert_fault(&storage, "episode_history").await;

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        storage
            .episode_files()
            .for_episode(e1)
            .await
            .expect("files")
            .is_empty(),
        "the next run removes the row",
    );
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    // Deliberately partial: history rows are compared by `kind` only; their
    // `id`, `episode_id`, `release_title`, `quality`, `error` and
    // `created_at` are not what the next run proves.
    assert_eq!(
        vec![EpisodeHistoryKind::Deleted],
        trail.iter().map(|row| row.kind).collect::<Vec<_>>(),
        "and records the delete exactly once",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_file_row_gone_before_its_clean_records_nothing() {
    use super::{EpisodePlan, PlannedEpisodeFile, clean_episode};
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let file = storage
        .episode_files()
        .for_episode(e1)
        .await
        .expect("files")
        .into_iter()
        .next()
        .expect("the seeded episode has a file");
    let file_id = file.id;
    let plan = EpisodePlan {
        episode_id: e1,
        series_id,
        series_title: "The Show".to_owned(),
        season: 1,
        number: 1,
        monitored: true,
        files: vec![PlannedEpisodeFile {
            file_id,
            path: file.path,
            bytes: file.size_bytes,
            quality: file.quality,
            grab_id: file.grab_id,
            backed_episodes: vec![e1],
            deletable: true,
        }],
    };
    // The out-of-band sweep retires the row after the plan has read it.
    assert!(
        storage
            .episode_files()
            .delete_vanished(file_id, &plan.files[0].path, at(days_ago(0)))
            .await
            .expect("the sweep retires the row"),
        "precondition: the sweep's retirement matched",
    );

    clean_episode(&storage, &plan, &mut BTreeMap::new())
        .await
        .expect("a row already gone does not fail the clean");

    assert!(!episode_path.exists(), "the file still leaves the disk");
    let trail = storage
        .episode_history()
        .by_episode(e1)
        .await
        .expect("history");
    // Deliberately partial: the sweep's row is identified by `kind` and the
    // note it carries; its `id`, `episode_id`, `quality`, `error` and
    // `created_at` are not what the clean proves.
    assert_eq!(
        vec![(
            EpisodeHistoryKind::Deleted,
            Some(format!(
                "file disappeared outside cider: {}",
                plan.files[0].path
            )),
        )],
        trail
            .into_iter()
            .map(|row| (row.kind, row.release_title))
            .collect::<Vec<_>>(),
        "a row already gone records no delete beyond the sweep's",
    );
    storage.close().await;
}

#[tokio::test]
async fn shared_season_pack_file_is_kept_when_a_sibling_is_unwatched() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, e2, _single) = seed_series(&storage, &dir).await;
    // Replace the single-episode file with a pack backing BOTH episodes.
    let pack_path = dir.path().join("s01e01-e02.mkv");
    std::fs::write(&pack_path, b"pack").expect("write pack");
    let files = storage.episode_files();
    let existing = files.for_episode(e1).await.expect("files");
    for file in existing {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear single file");
    }
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            pack_path.to_string_lossy().into_owned(),
            9,
            None,
            None,
            at(3),
        ))
        .await
        .expect("pack file");
    files.attach(pack.id, &[e1, e2]).await.expect("attach");

    let server = MockServer::start().await;
    // Only E01 is watched by quorum; E02 (backed by the same file) is not.
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND, "viewedAt": LONG_AGO }
        ]),
    )
    .await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(
        !episode.monitored,
        "the watched episode is still unmonitored"
    );
    assert!(
        pack_path.exists(),
        "a file shared with an unwatched sibling must stay on disk",
    );
    assert!(
        !storage
            .episode_files()
            .for_episode(e2)
            .await
            .expect("files")
            .is_empty(),
        "the sibling keeps its file row",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_started_execute_run_is_refused_while_the_policy_is_disabled() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);

    // The seeded row is disabled: execute is refused, report is allowed.
    let refused = engine.start_run(CleanupRunMode::Execute).await;
    assert!(
        matches!(refused, Err(CleanupError::Disabled)),
        "execute on a disabled policy must be rejected",
    );
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("a report starts while disabled, the refused start holding nothing back");
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["report".to_owned()]),
        (ended(&engine).await, recorded_modes(&storage, 1).await),
        "only the report run is recorded, and it leaves the state idle",
    );
    storage.close().await;
}

#[tokio::test]
async fn nothing_starts_on_stored_watch_accounts_that_are_not_a_list_of_accounts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_raw_watch_accounts(&storage, "[1]").await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);

    let run = engine.start_run(CleanupRunMode::Report).await;

    assert!(
        matches!(run, Err(CleanupError::Failed(_))),
        "a run under accounts it cannot read does not start: {run:?}",
    );
    assert_eq!(
        ManualCleanupRun::Idle,
        engine.manual_run(),
        "nothing started"
    );
    storage.close().await;
}

#[tokio::test]
async fn excluded_account_watch_does_not_reach_quorum() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, _movie_path) = seed_movie(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let bus = event_bus();

    // Only OWNER counts; FRIEND's watch is excluded → 1 < required 2.
    let excluding = CleanupPolicy {
        included: BTreeSet::from([OWNER]),
        ..policy(false)
    };
    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &excluding,
    )
    .await;

    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "excluding an account drops it below quorum",
    );
    storage.close().await;
}

#[tokio::test]
async fn any_two_of_five_accounts_deletes_what_two_watched_and_at_least_half_keeps_it() {
    let five = watch_accounts(&[
        (OWNER, "owner"),
        (FRIEND, "friend"),
        (OTHER, "other"),
        (4, "alex"),
        (5, "jo"),
    ]);
    let mut kept = Vec::new();
    for rule in [WatchQuorumRule::AtLeastHalf, WatchQuorumRule::AnyTwo] {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, _movie_path) = seed_movie(&storage, &dir).await;
        let server = MockServer::start().await;
        mount_plex(&server, watched_by_quorum()).await;
        let execute = resolve_policy(
            &CleanupSettings {
                report_only: false,
                watch_accounts: five.clone(),
                watch_quorum_rule: rule,
                ..settings_row()
            },
            None,
        );

        run_once(
            &storage,
            &event_bus(),
            &NoopLibraryPublisher,
            &plex_for(&server),
            &execute,
        )
        .await;

        kept.push(
            storage
                .movies()
                .by_id(movie_id)
                .await
                .expect("by_id")
                .is_some(),
        );
        storage.close().await;
    }

    assert_eq!(
        vec![true, false],
        kept,
        "two of five watched: at least half keeps the movie, any two deletes it",
    );
}

#[tokio::test]
async fn recent_watch_is_held_back_by_the_margin() {
    let TestStorage { storage, dir } = storage().await;
    let (movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let server = MockServer::start().await;
    let fresh = Timestamp::now().as_second();
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": OWNER, "viewedAt": LONG_AGO },
            { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": FRIEND, "viewedAt": fresh }
        ]),
    )
    .await;
    let bus = event_bus();

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .is_some(),
        "a watch inside the 48h margin holds the item back",
    );
    assert!(movie_path.exists());
    storage.close().await;
}

#[tokio::test]
async fn aborted_sweep_records_a_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    // No /accounts mock → the sweep fails and aborts with a reason.
    let bus = event_bus();

    let report = run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        Some("cider could not read what it needs from Plex. Its log says why.".to_owned()),
        report.reason,
        "an aborted sweep carries a reason",
    );
    let runs = storage.cleanup_runs().recent(10).await.expect("runs");
    assert_eq!(1, runs.len(), "even an aborted run is recorded");
    storage.close().await;
}

// Plex keeps an item's rating key across a file replacement, so its history
// mixes views of the file cider holds now with views of files that are gone.
// A view from before the item was deleted and acquired again is a view of
// something the household removed; it must not delete the fresh copy (and,
// for an episode, unmonitor it) behind the operator's back. An upgrade or an
// in-place adoption is not a deletion: the household did watch that episode
// or movie, and those views keep counting.

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_kept_on_views_from_before_the_deletion() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "the re-downloaded episode must survive: every qualifying view predates the \
             deletion its re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_kept_when_one_of_two_accounts_rewatched() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;
    let two_accounts = resolve_policy(
        &CleanupSettings {
            report_only: false,
            watch_accounts: watch_accounts(&[(OWNER, "owner"), (FRIEND, "friend")]),
            ..settings_row()
        },
        None,
    );

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &two_accounts,
    )
    .await;

    assert!(
        redownloaded.exists(),
        "a two-account household needs both watches of the re-downloaded file; the owner's \
             view predates the deletion and must not complete the quorum",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownloaded_after_cleanup_is_cleaned_once_the_quorum_rewatches_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, days_ago(REWATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !redownloaded.exists(),
        "the quorum watched the re-downloaded file past the margin, so it is cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_redownload_rewatched_inside_the_margin_is_held_back() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    let redownloaded = episode_redownloaded_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    let just_now = Timestamp::now().as_second() - 3_600;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, just_now),
                (FRIEND, just_now),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "a rewatch an hour ago is inside the 48h margin, so the file stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_upgraded_episode_is_still_cleaned_on_views_of_the_file_it_replaced() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    download_episode(
        &storage,
        &dir,
        e1,
        "s01e01.720p.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    let upgraded = download_episode(
        &storage,
        &dir,
        e1,
        "s01e01.1080p.mkv",
        EpisodeHistoryKind::Upgraded,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !upgraded.exists(),
        "an upgrade does not reset the watch state: the quorum watched this episode",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_episode_is_still_cleaned_on_views_from_before_the_adoption() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    let adopted = land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.on-disk.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !adopted.exists(),
        "adoption is not a deletion: the quorum watched the very file the scan adopted",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_episode_placed_again_after_an_out_of_band_delete_is_kept_on_views_from_before_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.first.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    episode_file_deleted_out_of_band(&storage, e1, days_ago(DELETED_DAYS_AGO)).await;
    let placed = land_episode_file(
        &storage,
        &dir,
        e1,
        "s01e01.again.mkv",
        EpisodeHistoryKind::Imported,
        None,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        placed.exists(),
        "the file placed after the out-of-band delete must survive: every qualifying view \
             predates the delete the sweep recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_readded_after_cleanup_is_kept_on_views_from_before_the_deletion() {
    let TestStorage { storage, dir } = storage().await;
    let readded = movie_readded_after_cleanup(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        readded.exists(),
        "the re-added movie must survive: every qualifying view predates the deletion its \
             re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_readded_after_cleanup_is_cleaned_once_the_quorum_rewatches_it() {
    let TestStorage { storage, dir } = storage().await;
    let readded = movie_readded_after_cleanup(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (OWNER, days_ago(REWATCHED_DAYS_AGO)),
                (FRIEND, days_ago(REWATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !readded.exists(),
        "the quorum watched the re-added movie past the margin, so it is cleaned",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_redownloaded_after_a_file_delete_is_kept_on_views_from_before_it() {
    let TestStorage { storage, dir } = storage().await;
    let movie_id = seed_movie_row(&storage, &dir, days_ago(FIRST_ACQUIRED_DAYS_AGO + 1)).await;
    download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.first.mkv",
        MovieHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    delete_movie_files(&storage, movie_id, days_ago(DELETED_DAYS_AGO)).await;
    let redownloaded = download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.again.mkv",
        MovieHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        redownloaded.exists(),
        "the re-downloaded movie must survive: every qualifying view predates the file \
             delete its re-download reversed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_upgraded_movie_is_still_cleaned_on_views_of_the_file_it_replaced() {
    let TestStorage { storage, dir } = storage().await;
    let movie_id = seed_movie_row(&storage, &dir, days_ago(FIRST_ACQUIRED_DAYS_AGO + 1)).await;
    download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.720p.mkv",
        MovieHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    let upgraded = download_movie(
        &storage,
        &dir,
        movie_id,
        "matrix.1080p.mkv",
        MovieHistoryKind::Upgraded,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !upgraded.exists(),
        "an upgrade does not reset the watch state: the quorum watched this movie",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_movie_is_still_cleaned_on_views_from_before_the_adoption() {
    let TestStorage { storage, dir } = storage().await;
    // The scan adds the movie and adopts its file in the same pass, at the
    // same instant, so the row is exactly as new as a re-added one.
    let adopted_at = days_ago(REACQUIRED_DAYS_AGO);
    let movie_id = seed_movie_row(&storage, &dir, adopted_at).await;
    let adopted = land_movie_file(
        &storage,
        &dir,
        movie_id,
        "matrix.on-disk.mkv",
        MovieHistoryKind::Imported,
        QualityTier::Unknown,
        adopted_at,
    )
    .await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            MOVIE_KEY,
            "movie",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        !adopted.exists(),
        "adoption is not a deletion: the quorum watched the very file the scan adopted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_remonitored_episode_stays_monitored_on_views_from_before_its_cleanup() {
    let TestStorage { storage, dir } = storage().await;
    let (_series, e1, _e2, _seeded) = seed_series(&storage, &dir).await;
    episode_remonitored_after_cleanup(&storage, &dir, e1).await;
    let server = MockServer::start().await;
    mount_plex(
        &server,
        views(
            EPISODE_KEY,
            "episode",
            &[
                (OWNER, days_ago(FIRST_WATCHED_DAYS_AGO)),
                (FRIEND, days_ago(FIRST_WATCHED_DAYS_AGO)),
            ],
        ),
    )
    .await;

    run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(
        episode.monitored,
        "the operator's re-monitor must survive while the re-download is pending: every \
             qualifying view predates the deletion",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_unreadable_history_skips_the_item_instead_of_deleting_it() {
    let TestStorage { storage, dir } = storage().await;
    let (_movie_id, movie_path) = seed_movie(&storage, &dir).await;
    let (_series, e1, _e2, episode_path) = seed_series(&storage, &dir).await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    cider_test_support::drop_table(&storage, "movie_history").await;
    cider_test_support::drop_table(&storage, "episode_history").await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: Vec::new(),
            accounts: mounted_accounts(),
            skipped: 2,
            reason: None,
        },
        report,
        "the movie and the episode are both skipped and nothing is planned, while the \
             sweep itself completes",
    );
    assert!(movie_path.exists(), "the movie file stays on disk");
    assert!(episode_path.exists(), "the episode file stays on disk");
    let episode = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("episode")
        .expect("present");
    assert!(episode.monitored, "a skipped episode stays monitored");
    storage.close().await;
}

#[tokio::test]
async fn a_pack_shared_with_a_sibling_watched_only_before_its_cleanup_stays_on_disk() {
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, e2, _seeded) = seed_series(&storage, &dir).await;
    episode_remonitored_after_cleanup(&storage, &dir, e1).await;
    let pack_path =
        land_season_pack(&storage, &dir, &[e1, e2], days_ago(REACQUIRED_DAYS_AGO)).await;
    let server = MockServer::start().await;
    // The quorum watched E01 only before its cleanup, and E02 from the pack.
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(REWATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(REWATCHED_DAYS_AGO) }
        ]),
    )
    .await;
    mount_sibling_episode(&server).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: vec![CleanupEpisode {
                series_id,
                series_title: "The Show".to_owned(),
                season: 1,
                episode: 2,
                file_deleted: false,
                bytes: 0,
            }],
            accounts: mounted_accounts(),
            skipped: 0,
            reason: None,
        },
        report,
        "only E02 is planned, and the pack it shares with E01 is not deleted",
    );
    assert!(
        pack_path.exists(),
        "the pack still backs E01, which the quorum has not watched since, so it stays on disk",
    );
    let first = storage
        .episodes()
        .by_id(e1)
        .await
        .expect("E01")
        .expect("present");
    assert!(first.monitored, "E01 stays monitored");
    let second = storage
        .episodes()
        .by_id(e2)
        .await
        .expect("E02")
        .expect("present");
    assert!(
        !second.monitored,
        "E02, watched from the pack, is unmonitored"
    );
    storage.close().await;
}

fn days_ago(days: i64) -> i64 {
    Timestamp::now().as_second() - days * DAY
}

fn views(rating_key: &str, kind: &str, watches: &[(i64, i64)]) -> serde_json::Value {
    watches
        .iter()
        .map(|&(account, viewed_at)| {
            serde_json::json!({
                "ratingKey": rating_key, "type": kind,
                "accountID": account, "viewedAt": viewed_at
            })
        })
        .collect()
}

// `seed_series` lands E01's fixture file with no history behind it; a timeline scenario starts from a file-less episode instead.
async fn clear_seeded_episode_files(storage: &Storage, episode_id: i64) {
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("seeded files") {
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("clear seeded file");
    }
}

async fn land_episode_file(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
    name: &str,
    kind: EpisodeHistoryKind,
    quality: Option<QualityTier>,
    landed_at: i64,
) -> std::path::PathBuf {
    let files = storage.episode_files();
    if kind == EpisodeHistoryKind::Upgraded {
        for previous in files.for_episode(episode_id).await.expect("current files") {
            files
                .delete_recorded(previous.id, &previous.path, previous.grab_id, &[], None)
                .await
                .expect("supersede file");
        }
    }
    let path = dir.path().join(name);
    std::fs::write(&path, b"episode").expect("write episode file");
    let path_text = path.to_string_lossy().into_owned();
    let file = files
        .create(&cider_storage::test_util::episode_file(
            path_text.clone(),
            7,
            quality,
            None,
            at(landed_at),
        ))
        .await
        .expect("episode file");
    files.attach(file.id, &[episode_id]).await.expect("attach");
    record_episode_event(storage, episode_id, kind, Some(path_text), landed_at).await;
    path
}

async fn download_episode(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
    name: &str,
    kind: EpisodeHistoryKind,
    landed_at: i64,
) -> std::path::PathBuf {
    record_episode_event(
        storage,
        episode_id,
        EpisodeHistoryKind::Grabbed,
        Some(name.to_owned()),
        landed_at - 3_600,
    )
    .await;
    land_episode_file(
        storage,
        dir,
        episode_id,
        name,
        kind,
        Some(QualityTier::WebDl1080p),
        landed_at,
    )
    .await
}

async fn record_episode_event(
    storage: &Storage,
    episode_id: i64,
    kind: EpisodeHistoryKind,
    release_title: Option<String>,
    occurred_at: i64,
) {
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind,
            release_title,
            quality: None,
            error: None,
            grab_id: None,
            created_at: at(occurred_at),
        })
        .await
        .expect("episode history");
}

async fn clean_episode_files(storage: &Storage, episode_id: i64, cleaned_at: i64) {
    storage
        .episodes()
        .set_monitored(episode_id, false)
        .await
        .expect("unmonitor");
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove episode file");
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &[], None)
            .await
            .expect("delete file row");
    }
    record_episode_event(
        storage,
        episode_id,
        EpisodeHistoryKind::Deleted,
        None,
        cleaned_at,
    )
    .await;
}

async fn episode_file_deleted_out_of_band(storage: &Storage, episode_id: i64, retired_at: i64) {
    let files = storage.episode_files();
    for file in files.for_episode(episode_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove episode file");
        files
            .delete_vanished(file.id, &file.path, at(retired_at))
            .await
            .expect("retire the file row");
    }
}

async fn episode_remonitored_after_cleanup(storage: &Storage, dir: &TempDir, episode_id: i64) {
    clear_seeded_episode_files(storage, episode_id).await;
    download_episode(
        storage,
        dir,
        episode_id,
        "s01e01.first.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(FIRST_ACQUIRED_DAYS_AGO),
    )
    .await;
    clean_episode_files(storage, episode_id, days_ago(DELETED_DAYS_AGO)).await;
    storage
        .episodes()
        .set_monitored(episode_id, true)
        .await
        .expect("operator re-monitors");
}

async fn land_season_pack(
    storage: &Storage,
    dir: &TempDir,
    episode_ids: &[i64],
    landed_at: i64,
) -> std::path::PathBuf {
    let path = dir.path().join("s01.pack.mkv");
    std::fs::write(&path, b"pack").expect("write pack");
    let path_text = path.to_string_lossy().into_owned();
    for &episode_id in episode_ids {
        record_episode_event(
            storage,
            episode_id,
            EpisodeHistoryKind::Grabbed,
            Some("s01.pack".to_owned()),
            landed_at - 3_600,
        )
        .await;
    }
    let files = storage.episode_files();
    let pack = files
        .create(&cider_storage::test_util::episode_file(
            path_text.clone(),
            9,
            None,
            None,
            at(landed_at),
        ))
        .await
        .expect("pack file");
    files
        .attach(pack.id, episode_ids)
        .await
        .expect("attach pack");
    for &episode_id in episode_ids {
        record_episode_event(
            storage,
            episode_id,
            EpisodeHistoryKind::Imported,
            Some(path_text.clone()),
            landed_at,
        )
        .await;
    }
    path
}

async fn episode_redownloaded_after_cleanup(
    storage: &Storage,
    dir: &TempDir,
    episode_id: i64,
) -> std::path::PathBuf {
    episode_remonitored_after_cleanup(storage, dir, episode_id).await;
    download_episode(
        storage,
        dir,
        episode_id,
        "s01e01.again.mkv",
        EpisodeHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await
}

async fn land_movie_file(
    storage: &Storage,
    dir: &TempDir,
    movie_id: i64,
    name: &str,
    event: MovieHistoryKind,
    quality: QualityTier,
    landed_at: i64,
) -> std::path::PathBuf {
    let files = storage.movie_files();
    let path = dir.path().join(name);
    std::fs::write(&path, b"movie").expect("write movie file");
    let path_text = path.to_string_lossy().into_owned();
    let landed = NewMovieHistory {
        movie_id,
        event,
        detail: Some(path_text.clone()),
        created_at: at(landed_at),
    };
    let current = files.by_movie(movie_id).await.expect("current files");
    let replaced = match current.first() {
        Some(previous) if event == MovieHistoryKind::Upgraded => files
            .delete_recorded(previous.id, &previous.path, previous.grab_id, &landed, None)
            .await
            .expect("replace file"),
        _ => false,
    };
    files
        .insert(&cider_storage::test_util::movie_file(
            movie_id,
            path_text.clone(),
            5,
            quality,
            at(landed_at),
        ))
        .await
        .expect("movie file");
    if !replaced {
        storage
            .movie_history()
            .insert(&landed)
            .await
            .expect("movie history");
    }
    path
}

async fn download_movie(
    storage: &Storage,
    dir: &TempDir,
    movie_id: i64,
    name: &str,
    event: MovieHistoryKind,
    landed_at: i64,
) -> std::path::PathBuf {
    record_movie_event(
        storage,
        movie_id,
        MovieHistoryKind::Grabbed,
        Some(name.to_owned()),
        landed_at - 3_600,
    )
    .await;
    land_movie_file(
        storage,
        dir,
        movie_id,
        name,
        event,
        QualityTier::WebDl1080p,
        landed_at,
    )
    .await
}

async fn record_movie_event(
    storage: &Storage,
    movie_id: i64,
    event: MovieHistoryKind,
    detail: Option<String>,
    occurred_at: i64,
) {
    storage
        .movie_history()
        .insert(&NewMovieHistory {
            movie_id,
            event,
            detail,
            created_at: at(occurred_at),
        })
        .await
        .expect("movie history");
}

async fn delete_movie_files(storage: &Storage, movie_id: i64, deleted_at: i64) {
    let files = storage.movie_files();
    let deleted = NewMovieHistory {
        movie_id,
        event: MovieHistoryKind::Deleted,
        detail: None,
        created_at: at(deleted_at),
    };
    for file in files.by_movie(movie_id).await.expect("current files") {
        std::fs::remove_file(&file.path).expect("remove movie file");
        files
            .delete_recorded(file.id, &file.path, file.grab_id, &deleted, None)
            .await
            .expect("delete file row");
    }
}

async fn movie_readded_after_cleanup(storage: &Storage, dir: &TempDir) -> std::path::PathBuf {
    let movie_id = seed_movie_row(storage, dir, days_ago(READDED_DAYS_AGO)).await;
    download_movie(
        storage,
        dir,
        movie_id,
        "matrix.again.mkv",
        MovieHistoryKind::Imported,
        days_ago(REACQUIRED_DAYS_AGO),
    )
    .await
}

// A grab of E01 by number whose release titles E02, its file recorded on
// E01 with the grab's and the import's history, as the import by number
// left it.
async fn record_misfiled_grab(storage: &Storage, dir: &TempDir, series_id: i64, e1: i64) {
    let release = "The.Show.2020.S01E01.Second.1080p.WEB-DL.x264-GRP";
    let grabbed_at = days_ago(FIRST_ACQUIRED_DAYS_AGO);
    let grab = storage
        .grab_history()
        .insert(&cider_storage::NewGrab {
            external_id: Some("hash-second".to_owned()),
            media_target: Some(cider_storage::GrabTarget {
                kind: cider_core::GrabTargetKind::Series,
                id: series_id,
            }),
            status: cider_core::GrabStatus::Imported,
            ..test_util::new_grab("rid-second", release, grabbed_at)
        })
        .await
        .expect("grab");
    let numbered = dir
        .path()
        .join("The Show")
        .join("Season 01")
        .join("The Show - S01E01 - Pilot WEBDL-1080p.mkv");
    std::fs::create_dir_all(numbered.parent().expect("season folder")).expect("mkdir");
    std::fs::write(&numbered, b"the second episode").expect("write");
    let file = storage
        .episode_files()
        .create(&cider_storage::NewEpisodeFile {
            path: numbered.to_string_lossy().into_owned(),
            size_bytes: 18,
            quality: Some(QualityTier::WebDl1080p),
            parsed: None,
            imported_at: at(grabbed_at),
            grab_id: Some(grab.id),
        })
        .await
        .expect("file");
    storage
        .episode_files()
        .attach(file.id, &[e1])
        .await
        .expect("attach");
    for (kind, release_title) in [
        (EpisodeHistoryKind::Grabbed, release.to_owned()),
        (EpisodeHistoryKind::Imported, file.path.clone()),
    ] {
        storage
            .episode_history()
            .record(&NewEpisodeHistory {
                episode_id: e1,
                kind,
                release_title: Some(release_title),
                quality: Some(QualityTier::WebDl1080p),
                error: None,
                grab_id: (kind == EpisodeHistoryKind::Grabbed).then_some(grab.id),
                created_at: at(grabbed_at),
            })
            .await
            .expect("history");
    }
}

// The boot re-file moves the file recorded on E01 onto E02, which its
// release's title names; the quorum watched E02 before, so not that file.
#[tokio::test]
async fn a_watch_before_the_re_file_moved_a_file_onto_its_episode_does_not_delete_it() {
    let TestStorage { storage, dir } = storage().await;
    let (series_id, e1, e2, _seeded) = seed_series(&storage, &dir).await;
    clear_seeded_episode_files(&storage, e1).await;
    for (episode, title) in [(e1, "Pilot"), (e2, "Second")] {
        storage
            .episodes()
            .update(
                episode,
                &cider_storage::EpisodeUpdate {
                    title: Some(title.to_owned()),
                    aired_at: None,
                    monitored: None,
                },
            )
            .await
            .expect("title");
    }
    record_misfiled_grab(&storage, &dir, series_id, e1).await;
    let refiled = cider_import::tv::refile::run(
        &storage,
        &[],
        &cider_import::AdoptionLock::default(),
        at(days_ago(REWATCHED_DAYS_AGO)),
    )
    .await;
    assert_eq!(1, refiled.moved, "the file moves onto E02");
    let moved = storage
        .episode_files()
        .for_episode(e2)
        .await
        .expect("E02 files")
        .into_iter()
        .next()
        .expect("E02 holds the file");
    let server = MockServer::start().await;
    mount_plex(
        &server,
        serde_json::json!([
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": OWNER,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) },
            { "ratingKey": SIBLING_EPISODE_KEY, "type": "episode", "accountID": FRIEND,
              "viewedAt": days_ago(FIRST_WATCHED_DAYS_AGO) }
        ]),
    )
    .await;
    mount_sibling_episode(&server).await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(false),
    )
    .await;

    assert!(
        report.episodes.is_empty(),
        "a watch before the re-file is not a watch of the file it moved: {report:?}",
    );
    assert!(
        std::path::Path::new(&moved.path).exists(),
        "the moved file stays on disk"
    );
    storage.close().await;
}

const PLEX_CALLS: usize = 5;
// Five answers together outlast the router's 30 s request timeout, each within the Plex client's own 10 s.
const PLEX_ANSWERS_AFTER: Duration = Duration::from_secs(8);

// Answers each request once the test releases it, telling the test which path was asked.
struct PacedPlex {
    pages: usize,
    asked: UnboundedSender<String>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Respond for PacedPlex {
    // Blocks the mock server's own thread, never the test's runtime.
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let asked = request.url.path().to_owned();
        let body = if asked == "/accounts" {
            serde_json::json!({ "MediaContainer": { "size": 1, "Account": [
                { "id": OWNER, "name": "owner" }
            ]}})
        } else {
            serde_json::json!({ "MediaContainer": {
                "size": 1, "totalSize": self.pages, "Metadata": [
                    { "ratingKey": MOVIE_KEY, "type": "movie", "accountID": OWNER,
                      "viewedAt": LONG_AGO }
                ]
            }})
        };
        let _ = self.asked.send(asked);
        let _ = self.release.lock().unwrap().recv();
        ResponseTemplate::new(200).set_body_json(body)
    }
}

struct Paced {
    server: MockServer,
    asks: UnboundedReceiver<String>,
    release: mpsc::Sender<()>,
}

async fn paced_plex() -> Paced {
    paced_plex_over(PLEX_CALLS - 1).await
}

async fn paced_plex_over(pages: usize) -> Paced {
    let (asked, asks) = unbounded_channel();
    let (release, released) = mpsc::channel();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(PacedPlex {
            pages,
            asked,
            release: Mutex::new(released),
        })
        .mount(&server)
        .await;
    Paced {
        server,
        asks,
        release,
    }
}

// The recorded runs' modes, newest first, once there are `count` of them.
async fn recorded_modes(storage: &Storage, count: usize) -> Vec<String> {
    let recorded = async {
        loop {
            let runs = storage.cleanup_runs().recent(10).await.expect("runs");
            if count <= runs.len() {
                return runs.into_iter().map(|run| run.mode).collect();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), recorded)
        .await
        .unwrap_or_default()
}

#[tokio::test]
async fn a_report_slower_than_the_request_timeout_is_still_recorded() {
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let api = AdminApi::over(|storage| RouterDeps {
        cleanup: Arc::new(engine_for(&storage, &server)),
        ..RouterDeps::for_tests(storage)
    })
    .await;
    let frozen = freeze_clock();

    let answers = async {
        for _ in 0..PLEX_CALLS {
            asks.recv().await.expect("the run asks Plex");
            tokio::time::advance(PLEX_ANSWERS_AFTER).await;
            release.send(()).expect("Plex waits for the release");
        }
    };
    let ((status, _body), _answered) = tokio::join!(
        api.request("POST", "/api/cleanup/run", None),
        tokio::time::timeout(Duration::from_mins(2), answers),
    );
    drop(frozen);
    tokio::time::resume();

    assert_eq!(
        (StatusCode::ACCEPTED, vec!["report".to_owned()]),
        (status, recorded_modes(&api.storage, 1).await),
        "the start is answered at once, and the run is recorded however long Plex takes",
    );
    api.storage.close().await;
}

// The pages of 11,508 views at 200 a page, a real library's history.
const LONG_HISTORY_PAGES: usize = 58;

#[tokio::test]
async fn cider_s_own_limit_never_holds_a_long_watch_history_for_a_minute() {
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex_over(LONG_HISTORY_PAGES).await;
    let TestStorage { storage, dir: _dir } = storage().await;
    let plex = build_plex(
        &PlexBlock {
            url: Some(server.uri()),
            token: Some(SecretString::new("token")),
            ..PlexBlock::default()
        },
        EgressPolicy::new(true),
    )
    .expect("the Plex settings build a client")
    .map(Arc::new);
    let engine = CleanupEngine::new(
        storage.clone(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        plex,
    );
    let frozen = freeze_clock();
    let started = tokio::time::Instant::now();

    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    let answers = async {
        for _ in 0..=LONG_HISTORY_PAGES {
            asks.recv().await.expect("the run asks Plex");
            tokio::time::advance(Duration::from_millis(50)).await;
            release.send(()).expect("Plex waits for the release");
        }
    };
    let _answered = tokio::time::timeout(Duration::from_mins(2), answers).await;
    let took = started.elapsed();
    drop(frozen);
    tokio::time::resume();

    assert!(
        took < Duration::from_secs(5),
        "Plex answered 59 calls in 50 ms each, and the run took {took:?}",
    );
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["report".to_owned()]),
        (ended(&engine).await, recorded_modes(&storage, 1).await),
        "the report is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_second_start_is_refused_while_a_started_run_lasts_and_not_after() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    let started = engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the first run starts");
    asks.recv().await.expect("the run asks Plex");

    let refused = engine.start_run(CleanupRunMode::Report).await;
    let running = engine.manual_run();
    drop(release);
    let first = ended(&engine).await;
    let again = engine.start_run(CleanupRunMode::Report).await;

    assert!(
        matches!(refused, Err(CleanupError::AlreadyRunning)),
        "one run at a time: {refused:?}",
    );
    assert_eq!(
        (started, ManualCleanupRun::Idle),
        (running, first),
        "the refused start leaves the running run as it was",
    );
    assert!(again.is_ok(), "an ended run refuses no start: {again:?}");
    ended(&engine).await;
    storage.close().await;
}

#[tokio::test]
async fn a_start_is_refused_while_the_scheduled_run_lasts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    let scheduled = fired(&engine);
    asks.recv().await.expect("the scheduled run asks Plex");

    let refused = engine.start_run(CleanupRunMode::Report).await;
    let state = engine.manual_run();
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    assert!(
        matches!(refused, Err(CleanupError::AlreadyRunning)),
        "the scheduled run counts as a run: {refused:?}",
    );
    assert_eq!(
        (ManualCleanupRun::Idle, vec!["execute".to_owned()]),
        (state, recorded_modes(&storage, 1).await),
        "the state is of runs started by hand, and only the scheduled run is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_scheduled_run_waits_for_a_started_report_and_then_runs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    let mut asked = vec![asks.recv().await.expect("the report asks Plex")];

    let scheduled = fired(&engine);
    tokio::task::yield_now().await;
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    while let Ok(path) = asks.try_recv() {
        asked.push(path);
    }
    let one_run = std::iter::once("/accounts")
        .chain(std::iter::repeat_n(
            "/status/sessions/history/all",
            PLEX_CALLS - 1,
        ))
        .collect::<Vec<_>>();
    assert_eq!(
        (
            one_run.repeat(2),
            vec!["execute".to_owned(), "report".to_owned()]
        ),
        (
            asked.iter().map(String::as_str).collect(),
            recorded_modes(&storage, 2).await,
        ),
        "the scheduled run asks Plex nothing until the report has ended, and is not skipped",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_scheduled_run_that_waited_cleans_nothing_once_the_policy_is_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release,
    } = paced_plex().await;
    let engine = engine_for(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the report starts");
    asks.recv().await.expect("the report asks Plex");

    let scheduled = fired(&engine);
    tokio::task::yield_now().await;
    store_policy(&storage, false).await;
    drop(release);
    scheduled.await.expect("the scheduled run ends");

    assert_eq!(
        vec!["report".to_owned()],
        recorded_modes(&storage, 1).await,
        "the policy is the one stored when the run's turn comes",
    );
    storage.close().await;
}

// An engine whose one attempt at each Plex request leaves no backoff to wait out.
fn engine_asking_once(storage: &Storage, server: &MockServer) -> CleanupEngine {
    CleanupEngine::new(
        storage.clone(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        Some(Arc::new(plex_asked(server, 1))),
    )
}

// Lets the Plex client's own 10 s run out once Plex is asked.
async fn time_out_plex(asks: &mut UnboundedReceiver<String>) {
    asks.recv().await.expect("the run asks Plex");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
}

// The recorded runs' modes and reasons, newest first.
async fn recorded_reasons(storage: &Storage) -> Vec<(String, Option<String>)> {
    storage
        .cleanup_runs()
        .recent(10)
        .await
        .expect("runs")
        .into_iter()
        .map(|run| {
            let report: CleanupReport =
                serde_json::from_str(&run.report).expect("a recorded report reads back");
            (run.mode, report.reason)
        })
        .collect()
}

#[tokio::test]
async fn a_started_run_plex_times_out_records_the_plain_reason_and_reads_idle() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Paced {
        server,
        mut asks,
        release: _held,
    } = paced_plex().await;
    let engine = engine_asking_once(&storage, &server);
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the run starts");

    time_out_plex(&mut asks).await;
    ended(&engine).await;

    assert_eq!(
        (
            ManualCleanupRun::Idle,
            vec![(
                "report".to_owned(),
                Some("Plex took too long to answer.".to_owned()),
            )],
        ),
        (engine.manual_run(), recorded_reasons(&storage).await),
        "a stopped run is over and among the recorded ones, in cider's own words",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_scheduled_run_plex_times_out_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    store_policy(&storage, true).await;
    let Paced {
        server,
        mut asks,
        release: _held,
    } = paced_plex().await;
    let scheduled = fired(&engine_asking_once(&storage, &server));

    time_out_plex(&mut asks).await;
    scheduled.await.expect("the scheduled run ends");

    assert_eq!(
        vec![(
            "execute".to_owned(),
            Some("Plex took too long to answer.".to_owned()),
        )],
        recorded_reasons(&storage).await,
        "a scheduled run tells it in the words a started one does",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stopped_run_tells_webhooks_the_plain_reason_and_nothing_plex_said() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let plex = MockServer::start().await;
    Mock::given(path("/accounts"))
        .respond_with(ResponseTemplate::new(401).set_body_string("no such token"))
        .mount(&plex)
        .await;
    let webhook = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&webhook)
        .await;
    let (bus, dispatcher) = EventBus::start(
        BusConfig::default(),
        vec![Subscriber::new(
            "hook",
            SafeWebhookUrl::from_url_trusted(webhook.uri().parse().expect("uri")),
            None,
            vec!["*".to_owned()],
        )],
    )
    .expect("event bus");

    run_once(
        &storage,
        &bus,
        &NoopLibraryPublisher,
        &plex_for(&plex),
        &policy(true),
    )
    .await;
    drop(bus);
    dispatcher.await.expect("the bus delivers what it holds");

    let told: Vec<serde_json::Value> = webhook
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| request.body_json::<serde_json::Value>().expect("json"))
        .map(|event| event["data"]["reason"].clone())
        .collect();
    assert_eq!(
        vec![serde_json::json!(
            "Plex did not accept cider's token. Check it under Settings → Media servers."
        )],
        told,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_whose_report_cannot_be_saved_reads_unsaved_until_the_next_start() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    let engine = engine_for(&storage, &server);
    cider_test_support::fail_inserts(&storage, "cleanup_runs").await;
    let before = Timestamp::now().as_second();

    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("the run starts");
    let ManualCleanupRun::Unsaved {
        mode,
        ended_at,
        message,
    } = ended(&engine).await
    else {
        panic!("a run with no recorded report reads unsaved");
    };
    let listed = recorded_reasons(&storage).await;
    cider_test_support::clear_insert_fault(&storage, "cleanup_runs").await;
    engine
        .start_run(CleanupRunMode::Report)
        .await
        .expect("an unsaved run refuses no start");

    assert_eq!(
        (
            CleanupRunMode::Report,
            "cider could not save the report. Its log says why.",
            Vec::new(),
            ManualCleanupRun::Idle,
        ),
        (mode, message.as_str(), listed, ended(&engine).await),
        "the lost run is not in the list, and the next run replaces it",
    );
    assert!(
        (before..=Timestamp::now().as_second()).contains(&ended_at),
        "it is dated when it ended",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_the_library_cannot_be_read_for_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    mount_plex(&server, watched_by_quorum()).await;
    cider_test_support::drop_table(&storage, "movies").await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        CleanupReport {
            movies: Vec::new(),
            episodes: Vec::new(),
            accounts: mounted_accounts(),
            skipped: 0,
            reason: Some(
                "cider could not match the watch history to the library. Its log says why."
                    .to_owned()
            ),
        },
        report,
    );
    storage.close().await;
}

#[tokio::test]
async fn a_run_over_a_plex_with_no_accounts_records_the_plain_reason() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let server = MockServer::start().await;
    Mock::given(path("/accounts"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "MediaContainer": { "size": 0, "Account": [] } }),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(path("/status/sessions/history/all"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "MediaContainer": { "size": 0, "totalSize": 0 } }),
            ),
        )
        .mount(&server)
        .await;

    let report = run_once(
        &storage,
        &event_bus(),
        &NoopLibraryPublisher,
        &plex_for(&server),
        &policy(true),
    )
    .await;

    assert_eq!(
        Some("Plex lists no accounts, so there are no watches to count.".to_owned()),
        report.reason,
    );
    storage.close().await;
}

#[test]
fn a_plex_failure_reads_as_cider_s_own_sentence_and_never_as_what_plex_said() {
    const SAID: &str = "http://plex.example/?X-Plex-Token=secret";
    let unreachable = |source| PlexError::Unreachable { source };
    let cases = [
        (
            PlexError::AuthFailed {
                reason: SAID.to_owned(),
            },
            RunFailure::PlexToken,
        ),
        (unreachable(HttpError::Timeout), RunFailure::PlexTimeout),
        (
            unreachable(HttpError::Connect(SAID.to_owned())),
            RunFailure::PlexUnreachable,
        ),
        (
            unreachable(HttpError::Decode(SAID.to_owned())),
            RunFailure::PlexUnread,
        ),
        (PlexError::Redirected, RunFailure::PlexUnread),
        (
            PlexError::NotFound {
                path: SAID.to_owned(),
            },
            RunFailure::PlexUnread,
        ),
        (
            PlexError::EgressRefused {
                source: http_test_util::egress_refused(SAID),
            },
            RunFailure::PlexUnread,
        ),
        (
            PlexError::Rejected {
                reason: SAID.to_owned(),
            },
            RunFailure::PlexUnread,
        ),
    ];
    for (err, expected) in cases {
        let sweep = RunFailure::from(&err);
        let plan = RunFailure::from(&PlanError::Plex(err));
        assert_eq!((expected, expected), (sweep, plan));
        assert!(
            !expected.to_string().contains("http"),
            "{expected:?} repeats no address",
        );
    }
    assert_eq!(
        RunFailure::Planning,
        RunFailure::from(&PlanError::File(SAID.to_owned())),
        "a failure of cider's own side is not Plex's",
    );
}

fn engine_for(storage: &Storage, server: &MockServer) -> CleanupEngine {
    CleanupEngine::new(
        storage.clone(),
        event_bus(),
        Arc::new(NoopLibraryPublisher),
        Some(Arc::new(plex_for(server))),
    )
}

fn fired(engine: &CleanupEngine) -> tokio::task::JoinHandle<()> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.fire().await })
}

async fn ended(engine: &CleanupEngine) -> ManualCleanupRun {
    let ended = async {
        while matches!(engine.manual_run(), ManualCleanupRun::Running { .. }) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("the run ends");
    engine.manual_run()
}

async fn store_policy(storage: &Storage, enabled: bool) {
    storage
        .cleanup_settings()
        .put(
            &CleanupSettingsUpdate {
                enabled,
                report_only: false,
                cadence: "daily".to_owned(),
                schedule_time: "05:00".to_owned(),
                weekday: None,
                margin_hours: 48,
                watch_accounts: Vec::new(),
                watch_quorum_rule: WatchQuorumRule::AtLeastHalf,
            },
            1,
        )
        .await
        .expect("the policy is stored");
}
