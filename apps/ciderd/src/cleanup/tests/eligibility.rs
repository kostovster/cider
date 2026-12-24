use std::collections::{BTreeMap, BTreeSet};

use cider_core::WatchQuorumRule;
use cider_events::NoopLibraryPublisher;
use cider_mediaserver::PlexWatchKind;
use cider_storage::CleanupSettings;
use cider_storage::test_util::{TestStorage, storage};
use jiff::Timestamp;
use wiremock::MockServer;

use super::super::{
    CleanupPolicy, EligibleKey, MIN_CLEANUP_MARGIN_HOURS, PlexHistoryEntry, WatchGroup,
    apply_shared_file_guard, eligible_keys, group_history, resolve_policy,
};
use super::{
    FRIEND, LONG_AGO, MOVIE_KEY, OTHER, OWNER, event_bus, mount_plex, plex_for, policy, run_once,
    seed_movie, settings_row, watch_accounts, watched_by_quorum,
};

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
    use super::super::FileEventKind::{Deleted, Failed, Grabbed, Imported, Upgraded};
    use super::super::{FileEvent, presence_start};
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
    use super::super::{EpisodePlan, PlannedEpisodeFile};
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
