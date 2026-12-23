use std::collections::BTreeSet;
use std::num::NonZeroU32;

use cider_core::{EpisodeHistoryKind, GrabTargetKind, MovieHistoryKind, TrackHistoryKind};
use cider_storage::repo::{
    ActivityMedia, DayAbout, DayOffset, DayOutcome, DayShow, NewEpisode, NewEpisodeHistory,
    NewSeason, TitleDay, TriedReason,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{GrabTarget, Storage};
use jiff::civil::date;
use jiff::tz;

use crate::feed::{
    episode_event, grab, movie_event, seed_album, seed_movie, seed_series, track_event,
};

const DAY: i64 = 86_400;
// 2026-11-10 00:00 UTC.
const TENTH: i64 = 1_794_268_800;
const NOON: i64 = 12 * 3_600;

const REFUSED: &str = "no file transferred: 5 rejected by the peer";
const NO_SONG: &str = "the download holds no copy of the wanted track";

#[tokio::test]
async fn one_title_on_one_day_is_one_row_whatever_it_tried() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _) = seed_album(&storage, "Mr. Scruff", "Mr. Scruff", 1).await;
    fail(&storage, album_target(album), "first", REFUSED, TENTH + 10).await;
    fail(&storage, album_target(album), "second", REFUSED, TENTH + 20).await;

    let days = every_day(&storage, DayShow::All).await;

    assert_eq!(1, days.len());
    assert_eq!(
        (
            date(2026, 11, 10),
            ActivityMedia::Album,
            album,
            "Mr. Scruff",
            Some("Mr. Scruff"),
            &DayAbout::Title,
        ),
        (
            days[0].day,
            days[0].title.media,
            days[0].title.id,
            days[0].title.title.as_str(),
            days[0].title.artist.as_deref(),
            &days[0].title.about,
        ),
    );
    assert_eq!(without(&[(REFUSED, 2)]), days[0].outcome);
}

#[tokio::test]
async fn a_day_is_cut_at_the_offset_never_at_utc_midnight() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _) = seed_album(&storage, "Mr. Scruff", "Mr. Scruff", 1).await;
    // 23:30 and 00:30 in a zone two hours east of UTC, then 02:30 of the same local day.
    for (release, time) in [
        ("late", TENTH - 9_000),
        ("before utc midnight", TENTH - 5_400),
        ("after utc midnight", TENTH + 1_800),
    ] {
        fail(&storage, album_target(album), release, REFUSED, time).await;
    }

    let days = every_day(&storage, DayShow::All).await;

    assert_eq!(
        vec![
            (date(2026, 11, 10), without(&[(REFUSED, 2)])),
            (date(2026, 11, 9), without(&[(REFUSED, 1)])),
        ],
        days.into_iter()
            .map(|day| (day.day, day.outcome))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_day_with_an_arrival_counts_the_copies_that_failed_before_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, tracks) = seed_album(&storage, "Nightmares on Wax", "Shape the Future", 3).await;
    fail(&storage, album_target(album), "before", REFUSED, TENTH + 10).await;
    for (track, time) in [(0, 20), (1, 20), (1, 30)] {
        track_event(
            &storage,
            tracks[track],
            TrackHistoryKind::Imported,
            None,
            TENTH + time,
        )
        .await;
    }
    fail(&storage, album_target(album), "after", REFUSED, TENTH + 40).await;

    assert_eq!(
        vec![DayOutcome::Arrived {
            first_copy: true,
            count: some(2),
            failed_copies: 1,
        }],
        outcomes(&every_day(&storage, DayShow::All).await),
        "a track recorded twice counts once, and a copy that failed after the last arrival is \
         left to the title's own page",
    );
}

#[tokio::test]
async fn a_day_of_better_copies_alone_is_no_first_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    movie_event(&storage, movie, MovieHistoryKind::Upgraded, TENTH).await;
    movie_event(&storage, movie, MovieHistoryKind::Upgraded, TENTH + DAY).await;
    movie_event(&storage, movie, MovieHistoryKind::Imported, TENTH + DAY + 1).await;

    let arrived = |first_copy| DayOutcome::Arrived {
        first_copy,
        count: some(1),
        failed_copies: 0,
    };
    assert_eq!(
        vec![arrived(true), arrived(false)],
        outcomes(&every_day(&storage, DayShow::All).await),
    );
}

#[tokio::test]
async fn a_day_without_an_arrival_says_whether_the_title_arrived_later() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    for (release, time) in [("early", TENTH), ("late", TENTH + 2 * DAY)] {
        fail(&storage, movie_target(movie), release, REFUSED, time).await;
    }
    movie_event(&storage, movie, MovieHistoryKind::Imported, TENTH + DAY).await;

    let later = |arrived_later| DayOutcome::Without {
        arrived_later,
        tried: vec![tried(REFUSED, 1)],
    };
    let all = outcomes(&every_day(&storage, DayShow::All).await);
    assert_eq!((&later(false), &later(true)), (&all[0], &all[2]));
    assert_eq!(
        vec![later(false)],
        outcomes(&every_day(&storage, DayShow::WithoutArrival).await),
    );
    assert_eq!(
        vec![date(2026, 11, 11)],
        every_day(&storage, DayShow::Arrived)
            .await
            .iter()
            .map(|day| day.day)
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn the_reasons_come_newest_first_with_their_copies() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _) = seed_album(&storage, "Furney", "Every Word", 1).await;
    for (release, reason, time) in [
        ("a", NO_SONG, 10),
        ("b", REFUSED, 20),
        ("c", NO_SONG, 30),
        ("d", REFUSED, 40),
        ("e", REFUSED, 50),
    ] {
        fail(&storage, album_target(album), release, reason, TENTH + time).await;
    }

    assert_eq!(
        vec![without(&[(REFUSED, 3), (NO_SONG, 2)])],
        outcomes(&every_day(&storage, DayShow::All).await),
    );
}

#[tokio::test]
async fn the_same_release_tried_twice_is_one_copy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _) = seed_album(&storage, "Furney", "Every Word", 1).await;
    for (reason, time) in [(NO_SONG, 10), (REFUSED, 20)] {
        // `grab` names a release by its title and its grab time.
        let id = grab(&storage, "same", Some(album_target(album)), 1).await;
        storage
            .grab_history()
            .fail_by_id(id, reason, TENTH + time)
            .await
            .expect("the grab fails");
    }

    assert_eq!(
        vec![without(&[(REFUSED, 1)])],
        outcomes(&every_day(&storage, DayShow::All).await),
        "the copy counts under its newest try's reason",
    );
}

#[tokio::test]
async fn a_series_failure_names_the_episode_or_the_season_its_grab_covered() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series, _, episodes) = seed_series(&storage, "Kindred", 2).await;
    let special = special_of(&storage, series).await;
    let target = GrabTarget {
        kind: GrabTargetKind::Series,
        id: series,
    };
    for (day, covered) in [
        (0, vec![episodes[0]]),
        (1, episodes.clone()),
        (2, vec![episodes[0], special]),
        (3, vec![]),
    ] {
        let id = fail(
            &storage,
            target,
            &format!("day {day}"),
            REFUSED,
            TENTH + day * DAY,
        )
        .await;
        for episode in covered {
            cover(&storage, id, episode).await;
        }
    }

    assert_eq!(
        vec![
            DayAbout::Title,
            DayAbout::Title,
            DayAbout::Season(2),
            episode_one(episodes[0]),
        ],
        every_day(&storage, DayShow::All)
            .await
            .into_iter()
            .map(|day| day.title.about)
            .collect::<Vec<_>>(),
        "a grab that recorded no episode, and one over two seasons, name the series",
    );
}

#[tokio::test]
async fn an_arrival_names_its_one_episode_or_its_one_season() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (series, _, episodes) = seed_series(&storage, "Tulsa King", 3).await;
    let special = special_of(&storage, series).await;
    for (day, landed) in [
        (0, vec![episodes[0]]),
        (1, vec![episodes[1], episodes[2]]),
        (2, vec![episodes[0], special]),
    ] {
        for episode in landed {
            episode_event(
                &storage,
                episode,
                EpisodeHistoryKind::Imported,
                TENTH + day * DAY,
            )
            .await;
        }
    }

    assert_eq!(
        vec![
            (DayAbout::Title, arrived(2)),
            (DayAbout::Season(2), arrived(2)),
            (episode_one(episodes[0]), arrived(1)),
        ],
        every_day(&storage, DayShow::Arrived)
            .await
            .into_iter()
            .map(|day| (day.title.about, day.outcome))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_failure_whose_title_left_the_library_is_not_listed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    fail(&storage, movie_target(movie), "gone", REFUSED, TENTH).await;
    let untitled = grab(&storage, "raw", None, 1).await;
    storage
        .grab_history()
        .fail_by_id(untitled, REFUSED, TENTH)
        .await
        .expect("the grab fails");
    storage
        .movies()
        .delete(movie)
        .await
        .expect("the movie goes");

    assert_eq!(
        Vec::<TitleDay>::new(),
        every_day(&storage, DayShow::All).await
    );
    assert_eq!(0, nothing_since(&storage, 0).await);
}

#[tokio::test]
async fn the_count_is_the_titles_of_the_rows_without_an_arrival() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_every_case(&storage).await;

    for since in [0, TENTH + DAY, TENTH + 2 * DAY, TENTH + 3 * DAY] {
        let listed: BTreeSet<i64> = every_day(&storage, DayShow::WithoutArrival)
            .await
            .iter()
            // A day of failures alone is dated by its newest failure.
            .filter(|day| since <= seconds_of(day))
            .map(|day| day.title.id)
            .collect();
        assert_eq!(
            listed.len(),
            usize::try_from(nothing_since(&storage, since).await).expect("a count"),
            "since {since}",
        );
    }
    assert_eq!(2, nothing_since(&storage, 0).await);
    assert_eq!(1, nothing_since(&storage, TENTH + 2 * DAY).await);
}

#[tokio::test]
async fn pages_never_skip_or_repeat_a_row_at_equal_times() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie = seed_movie(&storage, "Furiosa").await;
    let (series, _, episodes) = seed_series(&storage, "Severance", 1).await;
    let (first, _) = seed_album(&storage, "Pink Floyd", "Animals", 1).await;
    let (second, _) = seed_album(&storage, "Sun Ra", "Lanquidity", 1).await;
    for day in 0..2 {
        let time = TENTH + day * DAY;
        movie_event(&storage, movie, MovieHistoryKind::Imported, time).await;
        episode_event(&storage, episodes[0], EpisodeHistoryKind::Imported, time).await;
        for album in [first, second] {
            fail(
                &storage,
                album_target(album),
                &format!("{album} on {day}"),
                REFUSED,
                time,
            )
            .await;
        }
    }

    for limit in [1, 3] {
        let mut listed = Vec::new();
        let mut before = None;
        loop {
            let page = storage
                .activity()
                .days(DayShow::All, before, limit, offset())
                .await
                .expect("the days read");
            listed.extend(page.items.iter().map(|day| (day.day, day.title.id)));
            before = page.next;
            if before.is_none() {
                break;
            }
        }
        let on = |day| [(day, second), (day, first), (day, series), (day, movie)];
        assert_eq!(
            [on(date(2026, 11, 11)), on(date(2026, 11, 10))].concat(),
            listed,
            "{limit} a page",
        );
    }
}

// Two titles that got nothing, on the first and the third day; one that arrived the same
// day it failed, one that arrived later, and one that only arrived.
async fn seed_every_case(storage: &Storage) {
    let (nothing, _) = seed_album(storage, "Furney", "Every Word", 1).await;
    fail(storage, album_target(nothing), "n1", REFUSED, TENTH).await;
    let (still, _) = seed_album(storage, "Es-K", "MicroMacro", 1).await;
    fail(storage, album_target(still), "s1", REFUSED, TENTH).await;
    fail(
        storage,
        album_target(still),
        "s2",
        REFUSED,
        TENTH + 2 * DAY + NOON,
    )
    .await;
    let (same_day, tracks) = seed_album(storage, "Pink Floyd", "Animals", 1).await;
    fail(storage, album_target(same_day), "d1", REFUSED, TENTH).await;
    track_event(
        storage,
        tracks[0],
        TrackHistoryKind::Imported,
        None,
        TENTH + 1,
    )
    .await;
    let later = seed_movie(storage, "Furiosa").await;
    fail(storage, movie_target(later), "l1", REFUSED, TENTH + DAY).await;
    movie_event(storage, later, MovieHistoryKind::Upgraded, TENTH + 3 * DAY).await;
    let (_, _, episodes) = seed_series(storage, "Severance", 1).await;
    episode_event(storage, episodes[0], EpisodeHistoryKind::Imported, TENTH).await;
}

fn offset() -> DayOffset {
    DayOffset::of(tz::offset(2))
}

async fn every_day(storage: &Storage, show: DayShow) -> Vec<TitleDay> {
    storage
        .activity()
        .days(show, None, 50, offset())
        .await
        .expect("the days read")
        .items
}

async fn nothing_since(storage: &Storage, since: i64) -> u32 {
    storage
        .activity()
        .titles_without_arrival_since(since, offset())
        .await
        .expect("the count reads")
}

fn outcomes(days: &[TitleDay]) -> Vec<DayOutcome> {
    days.iter().map(|day| day.outcome.clone()).collect()
}

fn without(reasons: &[(&str, u32)]) -> DayOutcome {
    DayOutcome::Without {
        arrived_later: false,
        tried: reasons
            .iter()
            .map(|(reason, copies)| tried(reason, *copies))
            .collect(),
    }
}

fn arrived(count: u32) -> DayOutcome {
    DayOutcome::Arrived {
        first_copy: true,
        count: some(count),
        failed_copies: 0,
    }
}

fn tried(reason: &str, copies: u32) -> TriedReason {
    TriedReason {
        reason: reason.to_owned(),
        copies: some(copies),
    }
}

fn some(count: u32) -> NonZeroU32 {
    NonZeroU32::new(count).expect("a count above zero")
}

// The time a row's cursor opens with.
fn seconds_of(day: &TitleDay) -> i64 {
    day.cursor
        .to_string()
        .split('.')
        .next()
        .and_then(|time| time.parse().ok())
        .expect("a cursor's time")
}

const fn album_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Album,
        id,
    }
}

const fn movie_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Movie,
        id,
    }
}

async fn fail(
    storage: &Storage,
    target: GrabTarget,
    release: &str,
    reason: &str,
    ended_at: i64,
) -> i64 {
    let id = grab(storage, release, Some(target), 1).await;
    storage
        .grab_history()
        .fail_by_id(id, reason, ended_at)
        .await
        .expect("the grab fails");
    id
}

async fn cover(storage: &Storage, grab_id: i64, episode_id: i64) {
    storage
        .episode_history()
        .record(&NewEpisodeHistory {
            episode_id,
            kind: EpisodeHistoryKind::Grabbed,
            release_title: None,
            quality: None,
            error: None,
            grab_id: Some(grab_id),
            created_at: at(1),
        })
        .await
        .expect("the grab covers the episode");
}

async fn special_of(storage: &Storage, series_id: i64) -> i64 {
    let specials = storage
        .seasons()
        .create(&NewSeason {
            series_id,
            number: 0,
            monitored: false,
        })
        .await
        .expect("the specials");
    storage
        .episodes()
        .create(&NewEpisode {
            series_id,
            season_id: specials.id,
            number: 1,
            absolute_number: None,
            title: None,
            aired_at: None,
            monitored: false,
        })
        .await
        .expect("a special")
        .id
}

fn episode_one(id: i64) -> DayAbout {
    DayAbout::Episode {
        id,
        season: 2,
        number: 1,
        title: Some("Episode 1".to_owned()),
    }
}
