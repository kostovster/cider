use std::path::{Path, PathBuf};
use std::sync::Arc;

use cider_api::SearchMissingSummary;
use cider_core::{
    GrabStatus, GrabTargetKind, ImdbId, Language, LanguageCode, LeafWant, MovieHistoryKind,
    ProfileLanguage, QualityTier, TrackerKind,
};
use cider_download::{DownloadClientAuthKind, DownloadClientKind};
use cider_storage::test_util::{self, TestStorage, at, storage};
use cider_storage::{
    ConsecutiveFailures, GrabTarget, GrabbedBy, NewDownloadClient, NewGrab, Storage,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::media_files::LengthAnswer;
use cider_test_support::mocks::{
    EMPTY_FEED, FeedItem, failing_newznab_mock, feed, mount_search, torznab_item, tv_newznab_mock,
};
use jiff::fmt::rfc2822;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use tempfile::TempDir;
use wiremock::matchers;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::ClientList;
use crate::acquire::engine::due_for_recheck;
use crate::acquire::shared::test::{
    ALWAYS_BLOCKED_CLIENT_URL, Held, SOULSEEK_URL, held_response, qbit_adds, recorded_clients,
    seed_client,
};
use crate::acquire::strategy::TickMetrics;
use crate::acquire::test_support::no_throttle;
use crate::movies::MovieCollaborators;
use crate::movies::test_support::{
    ROUTED_MAGNET, ROUTED_RELEASE_TITLE, UHD_COPY, hold_file, hold_file_as, movie_target,
    quiet_collaborators, seed_four_k_movie, seed_indexer, seed_movie, seed_movie_in,
    seed_movie_wanting, seed_movie_with_imdb, seed_named_indexer, seed_usenet_indexer,
    unfetched_nzb_host,
};
use crate::reconcile::dead_post::{self, DeadPosts};

use super::{movie_search_once, movie_want};

#[derive(Debug, PartialEq, Eq)]
struct MovieTake {
    grabbed: usize,
    adds: usize,
}

#[tokio::test]
async fn a_movie_search_outcome_is_recorded_on_the_movie() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::MovieAcquisition::new(&collaborators);
    let movie = strategy
        .scopes(at(10_000))
        .await
        .expect("the monitored movies list")
        .into_iter()
        .find(|movie| movie.id == movie_id)
        .expect("the seeded movie is monitored");
    let outcome = TargetSearchOutcome::Grabbed {
        candidates: 3,
        release_title: "Test.Movie.2020.1080p.WEB-DL".to_owned(),
    };

    let sub = super::MovieSub {
        movie,
        owes_retry: false,
        want: super::MovieWant::File,
    };

    strategy
        .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
        .await
        .expect("the outcome is recorded");

    let stored = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
        .await
        .expect("the outcome reads back")
        .expect("the movie has an outcome");
    assert_eq!(
        (ActivitySubject::Movie(movie_id), at(10_000), outcome),
        (stored.subject, stored.at, stored.outcome),
        "the outcome is stored on the searched movie",
    );
    storage.close().await;
}

// A movie wanted for over 30 days is searched daily: five hours after a
// search that found nothing it is not due, while the 4 h re-search interval
// has passed.
#[tokio::test]
async fn a_movie_missing_for_over_thirty_days_is_not_searched_again_within_a_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let day = 86_400;
    let four_hours = SignedDuration::from_hours(4);

    let first = movie_search_once(&collaborators, four_hours, || at(40 * day)).await;
    let second = movie_search_once(&collaborators, four_hours, || at(40 * day + 5 * 3_600)).await;

    assert_eq!(
        (1, 0),
        (first.considered, second.considered),
        "a movie missing since day 0 is searched on day 40, then not again five hours on",
    );
    storage.close().await;
}

const HD_COPY: &str = "Test.Movie.2024.1080p.WEB-DL.x264-GRP";
const HD_720_COPY: &str = "Test.Movie.2024.720p.WEB-DL.x264-GRP";
const UHD_OTHER_COPY: &str = "Test.Movie.2024.2160p.WEB-DL.DDP5.1.x265-OTHER";

// A torrent indexer offering each `(title, seeders)`, a 4K-sized copy on a
// magnet of its own.
async fn indexer_offering(storage: &Storage, releases: &[(&str, u32)]) -> MockServer {
    let links: Vec<String> = (0..releases.len())
        .map(|index| format!("magnet:?xt=urn:btih:testmovie{index}"))
        .collect();
    let items: Vec<FeedItem<'_>> = releases
        .iter()
        .zip(&links)
        .map(|((title, seeders), link)| FeedItem {
            length: 20_000_000_000,
            seeders: Some(*seeders),
            ..torznab_item(title, link, 2040)
        })
        .collect();
    let server = MockServer::start().await;
    mount_search(&server, None, &feed(&items), None).await;
    seed_indexer(storage, &server).await;
    server
}

// A qBittorrent taking a grab of `torrent`.
async fn qbit_taking(storage: &Storage, torrent: &str) -> MockServer {
    let qbit = cider_test_support::mocks::qbittorrent_mock("cider", torrent, "/dl").await;
    seed_client(storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    qbit
}

async fn open_grab_titles(storage: &Storage) -> Vec<(String, Option<GrabTarget>)> {
    storage
        .grab_history()
        .list()
        .await
        .expect("grab history")
        .into_iter()
        .filter(|grab| grab.status == GrabStatus::Grabbed)
        .map(|grab| (grab.title, grab.media_target))
        .collect()
}

#[tokio::test]
async fn a_held_movie_below_its_cutoff_grabs_a_copy_its_profile_ranks_higher() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(HD_COPY, 80), (UHD_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;

    let metrics =
        movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            vec![(UHD_COPY.to_owned(), Some(movie_target(movie_id)))],
        ),
        (metrics, open_grab_titles(&storage).await),
        "a movie holding a Blu-ray 1080p under a 4K-cutoff profile grabs the 2160p copy, \
             not the 1080p web copy ranked below its file",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_held_movie_whose_releases_rank_no_higher_records_every_release_refused() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(HD_COPY, 80), (HD_720_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;

    let metrics =
        movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            (1, 0),
            Some(TargetSearchOutcome::AllRefused { candidates: 2 })
        ),
        ((metrics.considered, metrics.grabbed), outcome),
        "a search offering only copies ranked no higher than the held file grabs nothing \
             and records every release refused",
    );
    storage.close().await;
}

// The search goes by the held file's name, so a disk that does not answer
// holds up neither the loop nor "Search now".
#[tokio::test]
async fn the_search_for_a_better_copy_asks_no_held_movie_file() {
    for (extension, runtime, answer, sought) in [
        ("mkv", None, LengthAnswer::Hangs, true),
        ("mkv", None, LengthAnswer::Fails, true),
        ("avi", None, LengthAnswer::Fails, false),
        ("avi", Some(120), LengthAnswer::Hangs, true),
    ] {
        for by_hand in [false, true] {
            let lib = TempDir::new().expect("library dir");
            let TestStorage { storage, dir: _db } = storage().await;
            let root_path = lib.path().to_string_lossy();
            let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
            let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, runtime).await;
            let held = hold_file_as(&storage, lib.path(), movie_id, tiers[1], extension).await;
            std::fs::write(&held, answer.file_end()).expect("write the held file");
            let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
            let _qbit = qbit_taking(&storage, HD_COPY).await;

            let considered = if by_hand {
                search_missing_now(&storage, movie_id).await.considered
            } else {
                let collaborators = quiet_collaborators(&storage);
                let tick = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
                u32::try_from(tick.considered).expect("one movie")
            };

            assert_eq!(
                (
                    u32::from(sought),
                    usize::from(sought),
                    Vec::<PathBuf>::new()
                ),
                (
                    considered,
                    open_grab_titles(&storage).await.len(),
                    asked_beside(&held),
                ),
                "{extension}, {runtime:?}, {answer:?}, by hand: {by_hand}",
            );
            storage.close().await;
        }
    }
}

// What the stand-in leaves beside a file it hangs on or cannot read.
fn asked_beside(file: &Path) -> Vec<PathBuf> {
    ["hangs", "asked"]
        .map(|left| PathBuf::from(format!("{}.{left}", file.display())))
        .into_iter()
        .filter(|left| left.exists())
        .collect()
}

#[tokio::test]
async fn the_better_copy_search_never_grabs_a_release_the_movie_was_grabbed_with_before() {
    use cider_api::MovieLibrary as _;

    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    // The copy grabbed before ranks first on its seeders.
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80), (UHD_OTHER_COPY, 5)]).await;
    let _qbit = qbit_taking(&storage, UHD_OTHER_COPY).await;
    let collaborators = quiet_collaborators(&storage);
    let grabbed_before = collaborators
        .search(movie_id, at(9_000))
        .await
        .expect("the picker lists the copies")
        .releases
        .into_iter()
        .find(|release| release.title == UHD_COPY)
        .expect("the picker lists the copy grabbed before")
        .release_id;
    storage
        .grab_history()
        .insert(&NewGrab {
            status: GrabStatus::Failed,
            media_target: Some(movie_target(movie_id)),
            ..test_util::new_grab(&grabbed_before, UHD_COPY, 5_000)
        })
        .await
        .expect("the grab that failed");

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (
            1,
            vec![(UHD_OTHER_COPY.to_owned(), Some(movie_target(movie_id)))]
        ),
        (metrics.grabbed, open_grab_titles(&storage).await),
        "the search passes over the release the movie was grabbed with before and takes \
             the other 2160p copy",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_held_movie_below_its_cutoff_is_searched_again_after_a_day_not_four_hours() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
    let collaborators = quiet_collaborators(&storage);
    let four_hours = SignedDuration::from_hours(4);
    let hour = 3_600;

    let mut considered = Vec::new();
    for second in [10_000, 10_000 + 5 * hour, 10_000 + 24 * hour] {
        let tick = movie_search_once(&collaborators, four_hours, || at(second)).await;
        considered.push(tick.considered);
    }

    assert_eq!(
        vec![1, 0, 1],
        considered,
        "a movie sought for a better copy is searched at once, then not five hours on, \
             then a day after its search",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_held_file_of_a_tier_the_profile_does_not_rank_is_never_searched_for_a_better_copy() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::Unknown).await;
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;

    let metrics =
        movie_search_once(&quiet_collaborators(&storage), no_throttle(), || at(10_000)).await;

    assert_eq!(
        (0, Vec::new()),
        (metrics.considered, open_grab_titles(&storage).await),
        "a held file whose quality the profile cannot place is not searched for a better copy",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_dead_post_on_a_better_copy_grab_waits_for_the_movie_s_daily_turn() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
    let posts = DeadPosts::serve(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let started = Timestamp::now();
    let minutes = |count| started + SignedDuration::from_mins(count);
    storage
        .movies()
        .mark_searched(movie_id, minutes(-1))
        .await
        .expect("stamp the search that grabbed the dead post");

    posts.retire(&storage, 0, movie_target(movie_id), &[]).await;
    let four_hours = SignedDuration::from_hours(4);
    let at_once = movie_search_once(&collaborators, four_hours, || minutes(5)).await;
    let next_day = movie_search_once(&collaborators, four_hours, || minutes(24 * 60 + 5)).await;

    assert_eq!(
        (0, 1),
        (at_once.considered, next_day.considered),
        "a dead post on a better copy's grab owes no search at once; the movie is searched \
             on its next daily turn",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_loop_takes_missing_movies_before_better_copy_ones() {
    use crate::acquire::strategy::MediaAcquisition as _;

    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let held = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), held, QualityTier::BluRay1080p).await;
    let missing = seed_movie(&storage).await;
    let collaborators = quiet_collaborators(&storage);

    let walk: Vec<i64> = super::MovieAcquisition::new(&collaborators)
        .scopes(at(10_000))
        .await
        .expect("the monitored movies")
        .into_iter()
        .map(|movie| movie.id)
        .collect();

    assert_eq!(
        vec![missing, held],
        walk,
        "the missing movie is walked before the one sought for a better copy, though both \
             were never searched and the held one was added first",
    );
    storage.close().await;
}

#[tokio::test]
async fn search_missing_grabs_a_better_copy_of_a_held_movie_at_once() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;

    let summary = search_missing_now(&storage, movie_id).await;

    assert_eq!(
        (
            (1, 1),
            vec![(UHD_COPY.to_owned(), Some(movie_target(movie_id)))]
        ),
        (
            (summary.considered, summary.grabbed),
            open_grab_titles(&storage).await
        ),
        "Search missing on a held movie below its cutoff grabs the copy its profile ranks \
             higher",
    );
    storage.close().await;
}

#[tokio::test]
async fn search_missing_of_a_held_movie_leaves_its_daily_turn() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(HD_COPY, 80)]).await;
    let an_hour_before = at(10_000 - 3_600);
    storage
        .movies()
        .mark_searched(movie_id, an_hour_before)
        .await
        .expect("stamp the loop's search");

    let summary = search_missing_now(&storage, movie_id).await;

    let stamp = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("the movie reads")
        .expect("the movie exists")
        .movie
        .last_search_at;
    assert_eq!(
        (1, Some(an_hour_before)),
        (summary.considered, stamp),
        "a held movie the loop searched an hour ago is searched again on demand, and its \
             next daily search stays where the loop put it",
    );
    storage.close().await;
}

#[tokio::test]
async fn search_missing_of_a_held_movie_never_grabs_a_release_it_was_grabbed_with_before() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;
    let first = search_missing_now(&storage, movie_id).await;
    let grab = storage
        .grab_history()
        .list()
        .await
        .expect("grab history")
        .into_iter()
        .next()
        .expect("the first search grabbed the copy");
    storage
        .grab_history()
        .fail_by_id(grab.id, "the copy is damaged", 10_500)
        .await
        .expect("the grab fails");

    let second = search_missing_now(&storage, movie_id).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            1,
            0,
            Some(TargetSearchOutcome::AllJudged { candidates: 1 }),
            Vec::new()
        ),
        (
            first.grabbed,
            second.grabbed,
            outcome,
            open_grab_titles(&storage).await
        ),
        "a better copy whose grab failed is not fetched a second time for that movie",
    );
    storage.close().await;
}

#[tokio::test]
async fn search_missing_leaves_a_movie_at_its_cutoff_alone() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl2160p).await;
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
    let _qbit = qbit_taking(&storage, UHD_COPY).await;

    let summary = search_missing_now(&storage, movie_id).await;

    assert_eq!(
        ((0, 0), Vec::new()),
        (
            (summary.considered, summary.grabbed),
            open_grab_titles(&storage).await
        ),
        "a movie holding its profile's best wanted copy has nothing to search",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_picker_lists_copies_ranked_below_the_held_file() {
    use cider_api::MovieLibrary as _;

    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80), (HD_720_COPY, 80)]).await;

    let listed: Vec<String> = quiet_collaborators(&storage)
        .search(movie_id, at(10_000))
        .await
        .expect("the picker's search")
        .releases
        .into_iter()
        .map(|release| release.title)
        .collect();

    assert_eq!(
        vec![UHD_COPY.to_owned(), HD_720_COPY.to_owned()],
        listed,
        "the operator's list holds every copy of the movie, one ranked below its file too",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_release_list_grab_is_recorded_as_picked_and_a_loop_grab_is_not() {
    use cider_api::MovieLibrary as _;

    let mut chosen = Vec::new();
    for picked in [true, false] {
        let TestStorage { storage, dir: _db } = storage().await;
        let movie_id = seed_four_k_movie(&storage, "/data/movies").await;
        let _indexer = indexer_offering(&storage, &[(UHD_COPY, 80)]).await;
        let _qbit = qbit_taking(&storage, UHD_COPY).await;
        let collaborators = quiet_collaborators(&storage);

        if picked {
            let listed = collaborators
                .search(movie_id, at(10_000))
                .await
                .expect("the picker's search")
                .releases;
            collaborators
                .grab(
                    movie_id,
                    &super::to_search_result(listed.first().expect("the copy is listed")),
                    at(10_000),
                )
                .await
                .expect("the pick is grabbed");
        } else {
            movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
        }

        chosen.extend(
            storage
                .grab_history()
                .list()
                .await
                .expect("grab history")
                .into_iter()
                .map(|grab| grab.by),
        );
        storage.close().await;
    }

    assert_eq!(
        vec![GrabbedBy::Operator { episode_id: None }, GrabbedBy::Cider],
        chosen,
        "a pick from the movie's release list is the operator's, a grab of the loop is not",
    );
}

async fn search_missing_now(storage: &Storage, movie_id: i64) -> SearchMissingSummary {
    use cider_api::MovieLibrary as _;

    quiet_collaborators(storage)
        .search_missing(movie_id, at(10_000))
        .await
        .expect("search-missing")
        .expect("the movie exists")
}

async fn next_search_of_movie(storage: &Storage, id: i64) -> Timestamp {
    let axum::Json(status) = cider_api::acquisition_routes::movie::movie_acquisition(
        axum::extract::State(storage.clone()),
        axum::extract::State(cider_api::EventHub::new()),
        axum::extract::Path(id),
    )
    .await
    .expect("the acquisition status answers");
    status
        .next_search_at
        .expect("a missing movie has a next search")
        .parse()
        .expect("the next search is a timestamp")
}

#[tokio::test]
async fn a_movie_whose_usenet_post_is_dead_is_searched_again_at_the_next_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let started = Timestamp::now();
    let minutes = |count| started + SignedDuration::from_mins(count);
    storage
        .movies()
        .mark_searched(id, minutes(-1))
        .await
        .expect("stamp the search that grabbed the dead post");

    posts.retire(&storage, 0, movie_target(id), &[]).await;
    let due_now = next_search_of_movie(&storage, id).await <= Timestamp::now();
    let four_hours = SignedDuration::from_hours(4);
    let next = movie_search_once(&collaborators, four_hours, || minutes(5)).await;
    let after = movie_search_once(&collaborators, four_hours, || minutes(10)).await;

    assert_eq!(
        (true, 1, 0, true, ConsecutiveFailures::none()),
        (
            due_now,
            next.considered,
            after.considered,
            storage
                .blocklist()
                .release_ids()
                .await
                .expect("the blocklist")
                .contains(&dead_post::release_id(0)),
            storage
                .movie_history()
                .consecutive_failures(id)
                .await
                .expect("the failure streak"),
        ),
        "the dead post is blocklisted, backs nothing off and leaves the movie due once",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_eighth_dead_post_of_a_movie_in_a_day_backs_it_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let posts = DeadPosts::serve(&storage).await;
    let collaborators = quiet_collaborators(&storage);
    let mut searched = Vec::new();
    let mut failures = Vec::new();

    for job in 0..8 {
        posts.retire(&storage, job, movie_target(id), &[]).await;
        let now = Timestamp::now();
        let tick =
            movie_search_once(&collaborators, SignedDuration::from_hours(4), move || now).await;
        searched.push(tick.considered);
        let streak = storage
            .movie_history()
            .consecutive_failures(id)
            .await
            .expect("the failure streak");
        failures.push(streak.failure().map(|(count, _last)| count));
    }

    assert_eq!(
        (
            vec![1, 1, 1, 1, 1, 1, 1, 0],
            vec![None, None, None, None, None, None, None, Some(1)]
        ),
        (searched, failures),
        "seven dead posts are each followed by a search, the eighth by a backoff",
    );
    storage.close().await;
}

// Acceptance: a release seen on the indexer that parses to no quality
// tier never becomes a grab candidate, but is reported as `unmatched` so a
// parser gap is diagnosable.
#[tokio::test]
async fn tick_reports_an_unparseable_release_as_unmatched() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(1, metrics.considered, "the wanted movie is considered");
    assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
    assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
    assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
    assert_eq!(0, metrics.errored, "no grab was even attempted");
    let history = storage.movie_history().by_movie(id).await.expect("history");
    assert!(
        history
            .iter()
            .all(|row| row.event != MovieHistoryKind::Grabbed),
        "nothing was sent to a download client",
    );
    storage.close().await;
}

// An Italian-only release is the only one an indexer offers
// for an English-original movie under an English profile.
#[tokio::test]
async fn a_movie_whose_only_release_is_another_language_grabs_nothing() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie_in(
        &storage,
        None,
        ProfileLanguage::Only(Language::English),
        LanguageCode::parse("en"),
    )
    .await;
    let indexer = tv_newznab_mock(
        "Deadpool &amp; Wolverine (2024) WEBRip 1080p x264 EAC3 ITA-Lullozzo",
        "magnet:?xt=urn:btih:dpwitalianbeefcafef00dba5eba11feedfacade",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        TickMetrics {
            considered: 1,
            rejected: 1,
            unmatched: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the release is refused and reported, never grabbed",
    );
    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(id)])
        .await
        .expect("the outcome reads back")
        .expect("the search recorded an outcome");
    assert_eq!(
        TargetSearchOutcome::NoResults,
        outcome.outcome,
        "a search whose only release was refused ends as no_results",
    );
    storage.close().await;
}

// A search none of whose indexers answered found nothing because it never
// got an answer: it is a search error, not "no results".
#[tokio::test]
async fn a_movie_search_no_indexer_answered_is_a_search_error() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let indexer = failing_newznab_mock().await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(TargetSearchOutcome::SearchError),
        ),
        (metrics, outcome),
        "the search whose only indexer failed is errored and recorded as a search error",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_tick_with_no_enabled_indexer_does_nothing() {
    use cider_storage::{ActivitySubject, IndexerUpdate, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let indexer = failing_newznab_mock().await;
    seed_indexer(&storage, &indexer).await;
    let row = storage
        .indexers()
        .list()
        .await
        .expect("the indexers read")
        .first()
        .expect("the seeded indexer")
        .id;
    let enable = |enabled| {
        let storage = storage.clone();
        async move {
            storage
                .indexers()
                .update(
                    row,
                    &IndexerUpdate {
                        enabled: Some(enabled),
                        ..IndexerUpdate::default()
                    },
                    1_000,
                )
                .await
                .expect("the indexer updates")
                .expect("the indexer");
        }
    };
    let read = || {
        let storage = storage.clone();
        async move {
            let outcome = storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Movie(id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome);
            let searched = storage
                .movies()
                .by_id(id)
                .await
                .expect("the movie reads")
                .expect("the movie")
                .movie
                .last_search_at;
            (outcome, searched)
        }
    };
    let collaborators = quiet_collaborators(&storage);
    enable(false).await;

    let idle = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
    let after_idle = read().await;
    enable(true).await;
    let searched = movie_search_once(&collaborators, no_throttle(), || at(20_000)).await;

    assert_eq!(
        (
            (TickMetrics::default(), (None, None)),
            (
                1,
                (Some(TargetSearchOutcome::SearchError), Some(at(20_000)))
            ),
        ),
        ((idle, after_idle), (searched.considered, read().await)),
        "with no enabled indexer the tick searches, stamps and records nothing; once one \
             is enabled it searches and records as before",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_searched_by_hand_lists_its_only_source_sitting_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let server = failing_newznab_mock().await;
    seed_indexer(&storage, &server).await;
    let row = storage
        .indexers()
        .list()
        .await
        .expect("the indexers read")
        .first()
        .expect("the seeded indexer")
        .id;
    storage
        .sit_outs()
        .note_blocked(row, Timestamp::now().as_second(), "egress refused")
        .await
        .expect("the run begins");

    let body = search_by_hand(quiet_collaborators(&storage), id).await;

    let skipped: Vec<serde_json::Value> = body["skipped"]
        .as_array()
        .map(|skipped| skipped.iter().map(|s| s["indexer"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(
        vec![serde_json::json!("primary")],
        skipped,
        "the operator's search names the movie's only source, which sits out: {body}",
    );
    storage.close().await;
}

// An indexer's IMDb tag reaches the loop's acceptance step: a well-named
// release tagged as another title is rejected before any grab is tried.
#[tokio::test]
async fn tick_rejects_a_release_the_indexer_tags_as_another_film() {
    assert_eq!(
        TickMetrics {
            considered: 1,
            rejected: 1,
            ..TickMetrics::default()
        },
        tick_over_one_release(r#"<torznab:attr name="imdb" value="9999999"/>"#).await,
        "the release tagged as another film is rejected, never grabbed",
    );
}

// The control for the test above: untagged, the same release passes
// acceptance and is grabbed, so the rejection there is the id's doing and
// not the name rule's.
#[tokio::test]
async fn tick_grabs_the_same_release_when_the_indexer_tags_no_film() {
    assert_eq!(
        TickMetrics {
            considered: 1,
            grabbed: 1,
            ..TickMetrics::default()
        },
        tick_over_one_release("").await,
        "the untagged release is accepted and grabbed",
    );
}

const MAKING_OF_RELEASE_TITLE: &str = "Deadpool.Wolverine.Making.Of.2024.1080p.WEB-DL.x264-GROUP";

async fn seed_unreleased_movie(storage: &Storage) -> i64 {
    let id = seed_movie(storage).await;
    let movie = storage
        .movies()
        .by_id(id)
        .await
        .expect("movie")
        .expect("seeded")
        .movie;
    let patch = cider_storage::MovieMetadataPatch {
        imdb_id: movie.imdb_id,
        title: movie.title,
        original_title: movie.original_title,
        original_language: movie.original_language,
        year: movie.year,
        runtime_minutes: movie.runtime_minutes,
        overview: movie.overview,
        genres: movie.genres,
        poster_url: movie.poster_url,
        backdrop_url: movie.backdrop_url,
        in_cinemas_at: movie.in_cinemas_at,
        digital_release_at: Some(Timestamp::now() + SignedDuration::from_hours(24 * 365)),
        physical_release_at: movie.physical_release_at,
    };
    storage
        .movies()
        .update_metadata(id, &patch, at(3_000))
        .await
        .expect("update")
        .expect("movie");
    id
}

async fn seed_one_release_indexer(storage: &Storage, name: &str, title: &str) -> MockServer {
    let server = MockServer::start().await;
    let body = feed(&[FeedItem {
        kind: None,
        ..torznab_item(
            title,
            "magnet:?xt=urn:btih:dpwbyhanddeadbeefcafef00dba5eba11feedfa",
            2040,
        )
    }]);
    mount_search(&server, None, &body, None).await;
    seed_named_indexer(storage, name, &server).await;
    server
}

async fn search_by_hand(collaborators: Arc<MovieCollaborators>, id: i64) -> serde_json::Value {
    let library: Arc<dyn cider_api::MovieLibrary> = collaborators;
    let axum::Json(body) = cider_api::movie_routes::handlers::search_movie(
        axum::extract::State(Some(library)),
        axum::extract::Path(id),
    )
    .await
    .expect("the search answers");
    serde_json::to_value(body).expect("json")
}

#[tokio::test]
async fn a_movie_searched_by_hand_before_its_release_lists_releases_and_failures() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_unreleased_movie(&storage).await;
    let _found = seed_one_release_indexer(&storage, "primary", ROUTED_RELEASE_TITLE).await;
    let broken = failing_newznab_mock().await;
    seed_named_indexer(&storage, "broken", &broken).await;

    let body = search_by_hand(quiet_collaborators(&storage), id).await;

    assert_eq!(
        (
            serde_json::json!([ROUTED_RELEASE_TITLE]),
            serde_json::json!(["broken"]),
        ),
        (
            serde_json::Value::from(
                body["releases"]
                    .as_array()
                    .map(|releases| releases
                        .iter()
                        .map(|r| r["title"].clone())
                        .collect::<Vec<_>>())
                    .unwrap_or_default(),
            ),
            serde_json::Value::from(
                body["failures"]
                    .as_array()
                    .map(|failures| failures
                        .iter()
                        .map(|f| f["indexer"].clone())
                        .collect::<Vec<_>>())
                    .unwrap_or_default(),
            ),
        ),
        "the unreleased movie's release and the failed indexer are listed: {body}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_searched_by_hand_leaves_out_a_release_that_is_not_the_film() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    let _found = seed_one_release_indexer(&storage, "primary", MAKING_OF_RELEASE_TITLE).await;

    let body = search_by_hand(quiet_collaborators(&storage), id).await;

    assert_eq!(
        Some(0),
        body["releases"].as_array().map(Vec::len),
        "only releases naming the movie are offered: {body}",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_loop_still_holds_an_unreleased_movie_at_its_release_gate() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_unreleased_movie(&storage).await;
    let _found = seed_one_release_indexer(&storage, "primary", ROUTED_RELEASE_TITLE).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), Timestamp::now).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Movie(id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (0, Some(TargetSearchOutcome::AvailabilityBlocked)),
        (metrics.grabbed, outcome),
        "the loop grabs nothing and records the release gate",
    );
    storage.close().await;
}

#[test]
fn never_searched_movie_is_always_due() {
    let now = Timestamp::now();
    assert!(due_for_recheck(None, SignedDuration::from_hours(6), now));
}

#[test]
fn recently_searched_movie_is_throttled_then_due() {
    let now = Timestamp::now();
    let recent = now - SignedDuration::from_hours(1);
    assert!(
        !due_for_recheck(Some(recent), SignedDuration::from_hours(6), now),
        "searched 1h ago with a 6h recheck window is not due",
    );
    let stale = now - SignedDuration::from_hours(7);
    assert!(
        due_for_recheck(Some(stale), SignedDuration::from_hours(6), now),
        "searched 7h ago with a 6h recheck window is due again",
    );
}

#[tokio::test]
async fn fresh_monitored_movie_is_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    assert_eq!(
        Some(LeafWant::File),
        movie_want(&storage, id).await.expect("wanted check"),
        "a monitored movie with no file and no grab is wanted",
    );
}

#[tokio::test]
async fn imported_movie_is_not_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    storage
        .movie_files()
        .insert(&cider_storage::test_util::movie_file(
            id,
            "/data/movies/Deadpool & Wolverine (2024).mkv".to_owned(),
            22_000_000_000,
            QualityTier::WebDl1080p,
            at(3_000),
        ))
        .await
        .expect("insert file");
    assert_eq!(
        None,
        movie_want(&storage, id).await.expect("wanted check"),
        "a movie with a landed file at its cutoff is satisfied",
    );
}

#[tokio::test]
async fn a_held_movie_whose_better_copy_downloads_is_not_wanted_again() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    hold_file(&storage, lib.path(), id, QualityTier::BluRay1080p).await;
    let sought = movie_want(&storage, id).await.expect("wanted check");
    insert_open_movie_grab(&storage, id, "hash-open").await;

    assert_eq!(
        (true, None),
        (
            matches!(sought, Some(LeafWant::BetterCopy(_))),
            movie_want(&storage, id).await.expect("wanted check"),
        ),
        "a movie below its cutoff is sought for a better copy until a grab of one is open",
    );
}

async fn insert_open_movie_grab(storage: &Storage, id: i64, external_id: &str) {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(external_id.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            }),
            ..test_util::new_grab("rid-open", "some.release.1080p", at(3_000).as_second())
        })
        .await
        .expect("insert open grab");
}

#[tokio::test]
async fn grabbed_but_not_imported_movie_is_not_wanted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    insert_open_movie_grab(&storage, id, "hash-open").await;
    assert_eq!(
        None,
        movie_want(&storage, id).await.expect("wanted check"),
        "a movie with an open grab awaiting import must not be re-grabbed",
    );
}

#[tokio::test]
async fn imported_grab_with_no_file_is_wanted_again() {
    // A grab flipped to `imported` (the file since gone — no movie_files row)
    // no longer freezes the movie: with no open grab it is wanted again so the
    // loop re-acquires it.
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    insert_open_movie_grab(&storage, id, "hash-open").await;
    storage
        .grab_history()
        .mark_imported_by_client_handle(1, "hash-open", None, 300)
        .await
        .expect("flip imported");
    assert_eq!(
        Some(LeafWant::File),
        movie_want(&storage, id).await.expect("wanted check"),
        "an imported grab with the file since gone is wanted again",
    );
}

#[tokio::test]
async fn failed_grab_with_no_file_is_wanted_again() {
    // A grab the reconciler retired as `failed` re-opens the movie: no open
    // grab remains and no file landed, so it is wanted for a fresh attempt.
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_movie(&storage).await;
    insert_open_movie_grab(&storage, id, "hash-open").await;
    storage
        .grab_history()
        .fail_by_client_handle(1, "hash-open", "stalled", 300)
        .await
        .expect("flip failed");
    assert_eq!(
        Some(LeafWant::File),
        movie_want(&storage, id).await.expect("wanted check"),
        "a failed grab must re-open the movie for another attempt",
    );
}

#[tokio::test]
async fn a_movie_loop_grab_records_the_routed_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, &indexer).await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        TickMetrics {
            considered: 1,
            grabbed: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the loop grabbed the release",
    );
    assert_eq!(
        vec![qbit_id],
        recorded_clients(&storage).await,
        "the grab row names the client that took the release",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_loop_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            vec![qbit_id],
        ),
        (metrics, recorded_clients(&storage).await),
        "the loop grab passes over the blocked client and lands on the next qBittorrent",
    );
    storage.close().await;
}

// The only stored client is blocked, so a grab that built a router of its
// own would be refused; the tick's router takes the release.
#[tokio::test]
async fn a_movie_loop_grab_routes_through_the_tick_s_router() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, &indexer).await;
    let stored = seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    let client = FakeDownloadClient::new();
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::MovieAcquisition {
        clients: Arc::new(ClientList::qbittorrent(stored, client.clone())),
        ..super::MovieAcquisition::new(&collaborators)
    };

    let metrics = crate::acquire::engine::run_loop(&strategy, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                grabbed: 1,
                ..TickMetrics::default()
            },
            1,
            vec![stored],
        ),
        (
            metrics,
            client.enqueued_count(),
            recorded_clients(&storage).await
        ),
        "the loop grab goes to the client the tick's router took",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_loop_passes_over_a_release_only_a_blocked_client_takes() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, ROUTED_MAGNET).await;
    seed_indexer(&storage, &indexer).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        ALWAYS_BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Sabnzbd,
        "http://127.0.0.1:8085",
    )
    .await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                rejected: 1,
                ..TickMetrics::default()
            },
            Some(TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            Vec::new(),
        ),
        (
            metrics,
            storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Movie(movie_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
            storage
                .movie_history()
                .by_movie(movie_id)
                .await
                .expect("history"),
        ),
        "the magnet only the blocked client takes is passed over: no grab, no history",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_unmonitored_while_its_search_runs_is_not_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let taken = search_with_the_search_held(&storage, async |movie_id| {
        assert!(
            storage
                .movies()
                .set_monitored(movie_id, false)
                .await
                .expect("the unmonitor is stored"),
            "the seeded movie is unmonitored",
        );
    })
    .await;

    assert_eq!(
        MovieTake {
            grabbed: 0,
            adds: 0
        },
        taken,
        "the movie stopped being wanted before its release was grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_deleted_while_its_search_runs_is_not_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let taken = search_with_the_search_held(&storage, async |movie_id| {
        let _ = storage
            .movies()
            .delete(movie_id)
            .await
            .expect("the movie row is deleted");
    })
    .await;

    assert_eq!(
        MovieTake {
            grabbed: 0,
            adds: 0
        },
        taken,
        "a movie deleted during its search is not grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_search_does_not_dial_a_music_only_indexer() {
    use wiremock::matchers::{method, path};

    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let movies_indexer =
        one_movie_release_indexer(ROUTED_MAGNET, 4_000_000_000, Timestamp::now(), Some(40)).await;
    seed_indexer(&storage, &movies_indexer).await;
    let music_indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(EMPTY_FEED))
        .mount(&music_indexer)
        .await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "music only",
            TrackerKind::Torznab,
            &format!("{}/api", music_indexer.uri()),
            &[3040],
        ))
        .await
        .expect("the music-only indexer is stored");
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    let requests = async |server: &MockServer| {
        server
            .received_requests()
            .await
            .expect("the mock records its requests")
            .len()
    };
    assert_eq!(
        (true, 0),
        (
            0 < requests(&movies_indexer).await,
            requests(&music_indexer).await
        ),
        "the movie indexer is asked and the indexer serving only music categories is not",
    );
    storage.close().await;
}

async fn search_with_the_search_held<F>(storage: &Storage, meanwhile: F) -> MovieTake
where
    F: AsyncFnOnce(i64),
{
    use wiremock::matchers::{method, path, query_param};

    let movie_id = seed_movie(storage).await;
    let Held {
        response,
        arrived,
        release,
    } = held_response(ResponseTemplate::new(200).set_body_string(feed(&[FeedItem {
        length: 4_000_000_000,
        kind: None,
        seeders: Some(40),
        ..torznab_item(ROUTED_RELEASE_TITLE, ROUTED_MAGNET, 2040)
    }])));
    let indexer = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(response)
        .mount(&indexer)
        .await;
    seed_indexer(storage, &indexer).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(storage);

    let interrupt = async {
        arrived.await.expect("the movie search reaches the indexer");
        meanwhile(movie_id).await;
        release
            .send(())
            .expect("the movie search is still held at the indexer");
    };
    let (metrics, ()) = tokio::join!(
        movie_search_once(&collaborators, no_throttle(), || at(10_000)),
        interrupt,
    );
    MovieTake {
        grabbed: metrics.grabbed,
        adds: qbit_adds(&qbit).await,
    }
}

async fn one_movie_release_indexer(
    link: &str,
    size: u64,
    published: Timestamp,
    seeders: Option<u32>,
) -> MockServer {
    let body = feed(&[FeedItem {
        length: size,
        kind: None,
        pub_date: rfc2822::to_string(&published.to_zoned(TimeZone::UTC)).expect("an rfc 2822 date"),
        seeders,
        ..torznab_item(ROUTED_RELEASE_TITLE, link, 2040)
    }]);
    let server = MockServer::start().await;
    mount_search(&server, None, &body, None).await;
    server
}

async fn sabnzbd_accepting_one_upload() -> MockServer {
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("mode", "get_cats"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(query_param("mode", "addfile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"status": true, "nzo_ids": ["979103e1-9d17-4126-8b44-743df2d49cf7"]}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    server
}

// A torrent indexer and a Usenet indexer offering the movie at an equal
// score: the loop grabs the Usenet copy on SABnzbd.
#[tokio::test]
async fn the_movie_loop_grabs_the_usenet_copy_on_a_tie() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let torrents =
        one_movie_release_indexer(ROUTED_MAGNET, 900_000_000, Timestamp::now(), Some(150)).await;
    seed_indexer(&storage, &torrents).await;
    let usenet = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/getnzb/1.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#
                .as_slice(),
            "application/x-nzb",
        ))
        .mount(&usenet)
        .await;
    let usenet_feed = one_movie_release_indexer(
        &format!("{}/getnzb/1.nzb", usenet.uri()),
        950_000_000,
        at(1_700_000_000),
        None,
    )
    .await;
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "usenet",
            TrackerKind::Newznab,
            &format!("{}/api", usenet_feed.uri()),
            &[2040],
        ))
        .await
        .expect("indexer");
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let sab = sabnzbd_accepting_one_upload().await;
    let sab_id = storage
        .download_clients()
        .create(&cider_storage::NewDownloadClient {
            auth_kind: DownloadClientAuthKind::ApiKey,
            password: Some("sab-key".to_owned()),
            ..test_util::new_download_client("sab", DownloadClientKind::Sabnzbd, &sab.uri())
        })
        .await
        .expect("create the SABnzbd client")
        .id;
    let collaborators = quiet_collaborators(&storage);

    movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        (vec![sab_id], 0),
        (recorded_clients(&storage).await, qbit_adds(&qbit).await),
        "the Usenet copy is grabbed on SABnzbd, the torrent copy is not",
    );
    storage.close().await;
}

fn usenet_client(
    kind: DownloadClientKind,
    server: &MockServer,
    login: Option<(Option<&str>, &str)>,
) -> NewDownloadClient {
    NewDownloadClient {
        auth_kind: if matches!(kind, DownloadClientKind::Nzbget) {
            DownloadClientAuthKind::Password
        } else {
            DownloadClientAuthKind::ApiKey
        },
        username: login.and_then(|(username, _secret)| username.map(str::to_owned)),
        password: login.map(|(_username, secret)| secret.to_owned()),
        ..test_util::new_download_client(kind.as_str(), kind, &server.uri())
    }
}

async fn sabnzbd_answering_uploads(reply: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(matchers::method("GET"))
        .and(matchers::query_param("mode", "get_cats"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"categories": ["*", "cider"]})),
        )
        .mount(&server)
        .await;
    Mock::given(matchers::method("POST"))
        .and(matchers::query_param("mode", "addfile"))
        .respond_with(reply)
        .mount(&server)
        .await;
    server
}

async fn nzbget_appending_as(nzbid: i64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(matchers::method("POST"))
        .and(matchers::path("/jsonrpc"))
        .and(matchers::body_partial_json(
            serde_json::json!({"method": "append"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": nzbid})),
        )
        .mount(&server)
        .await;
    server
}

const AN_NZB: &[u8] =
    br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#;

fn nzb_served() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(AN_NZB, "application/x-nzb")
}

async fn blocklisted_after_two_usenet_grabs(
    nzb: ResponseTemplate,
    client: NewDownloadClient,
) -> bool {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let usenet = MockServer::start().await;
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/getnzb/1.nzb"))
        .respond_with(nzb)
        .mount(&usenet)
        .await;
    let feed = one_movie_release_indexer(
        &format!("{}/getnzb/1.nzb", usenet.uri()),
        950_000_000,
        at(1_700_000_000),
        None,
    )
    .await;
    seed_usenet_indexer(&storage, &feed).await;
    storage
        .download_clients()
        .create(&client)
        .await
        .expect("create the Usenet client");
    let collaborators = quiet_collaborators(&storage);

    movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
    // Five hours on: past the 4 h backoff a failed grab may start.
    movie_search_once(&collaborators, no_throttle(), || at(28_000)).await;

    let blocklisted = !storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist reads")
        .is_empty();
    storage.close().await;
    blocklisted
}

#[tokio::test]
async fn a_release_whose_nzb_link_is_gone_is_blocklisted_after_two_grabs() {
    let mut blocklisted = Vec::new();
    for status in [404, 410] {
        let sab = sabnzbd_answering_uploads(nzb_served()).await;
        blocklisted.push(
            blocklisted_after_two_usenet_grabs(
                ResponseTemplate::new(status),
                usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
            )
            .await,
        );
    }
    assert_eq!(
        vec![true, true],
        blocklisted,
        "an NZB link answered 404 or 410 twice blocklists the release",
    );
}

#[tokio::test]
async fn an_nzb_fetch_the_indexer_failed_never_blocklists_the_release() {
    let answers = [
        ResponseTemplate::new(500),
        ResponseTemplate::new(429),
        ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?><error code="500" description="Request limit reached"/>"#
                .as_slice(),
            "text/xml",
        ),
        ResponseTemplate::new(200).set_body_raw(
            b"<!DOCTYPE html><html><head><title>Just a moment...</title></head></html>"
                .as_slice(),
            "text/html",
        ),
    ];
    let mut blocklisted = Vec::new();
    for answer in answers {
        let sab = sabnzbd_answering_uploads(nzb_served()).await;
        blocklisted.push(
            blocklisted_after_two_usenet_grabs(
                answer,
                usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
            )
            .await,
        );
    }
    assert_eq!(
        vec![false; 4],
        blocklisted,
        "a 500, a 429, a request-limit reply or a challenge page blocklists nothing",
    );
}

// SABnzbd refusing the NZB without a reason is its verdict on the file
// (empty, not an NZB, or a duplicate); a refusal in its own words, such as a
// key error, or its host-name check is the operator's setup.
#[tokio::test]
async fn sabnzbd_refusing_the_nzb_itself_blocklists_it_and_its_own_refusals_never() {
    let replies = [
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": false})),
        ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({"status": false, "error": "API Key Incorrect"})),
        ResponseTemplate::new(403).set_body_string(
            "Access denied - Hostname verification failed: https://sabnzbd.org/hostname-check",
        ),
    ];
    let mut blocklisted = Vec::new();
    for reply in replies {
        let sab = sabnzbd_answering_uploads(reply).await;
        blocklisted.push(
            blocklisted_after_two_usenet_grabs(
                nzb_served(),
                usenet_client(DownloadClientKind::Sabnzbd, &sab, Some((None, "sab-key"))),
            )
            .await,
        );
    }
    assert_eq!(
        vec![true, false, false],
        blocklisted,
        "only SABnzbd's refusal of the NZB itself blocklists the release",
    );
}

// NZBGet answering an append with no job refuses the NZB itself; an NZBGet
// client stored with no login is the operator's setup.
#[tokio::test]
async fn nzbget_refusing_the_nzb_blocklists_it_and_a_client_with_no_login_never() {
    let refusing = nzbget_appending_as(0).await;
    let refused = blocklisted_after_two_usenet_grabs(
        nzb_served(),
        usenet_client(
            DownloadClientKind::Nzbget,
            &refusing,
            Some((Some("nzbget"), "secret")),
        ),
    )
    .await;
    let unconfigured = nzbget_appending_as(7).await;
    let no_login = blocklisted_after_two_usenet_grabs(
        nzb_served(),
        usenet_client(DownloadClientKind::Nzbget, &unconfigured, None),
    )
    .await;
    assert_eq!(
        (true, false),
        (refused, no_login),
        "NZBGet's refusal of the NZB blocklists it; a client with no login never does",
    );
}

#[tokio::test]
async fn a_broken_nzb_refused_twice_is_blocklisted_and_the_next_copy_is_grabbed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_movie(&storage).await;
    let links = MockServer::start().await;
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/getnzb/broken.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file subject="&quot;movie.mkv&quot;"><segments>"#
                .as_slice(),
            "application/x-nzb",
        ))
        .mount(&links)
        .await;
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/getnzb/good.nzb"))
        .respond_with(nzb_served())
        .mount(&links)
        .await;
    // The two copies score alike, so the smaller, broken one ranks first.
    let broken = one_movie_release_indexer(
        &format!("{}/getnzb/broken.nzb", links.uri()),
        900_000_000,
        at(1_700_000_000),
        None,
    )
    .await;
    let good = one_movie_release_indexer(
        &format!("{}/getnzb/good.nzb", links.uri()),
        950_000_000,
        at(1_700_000_000),
        None,
    )
    .await;
    for (name, feed) in [("broken", &broken), ("good", &good)] {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Newznab,
                &format!("{}/api", feed.uri()),
                &[2040],
            ))
            .await
            .expect("indexer");
    }
    let sab = sabnzbd_answering_uploads(ResponseTemplate::new(200).set_body_json(
        serde_json::json!({"status": true, "nzo_ids": ["979103e1-9d17-4126-8b44-743df2d49cf7"]}),
    ))
    .await;
    storage
        .download_clients()
        .create(&usenet_client(
            DownloadClientKind::Sabnzbd,
            &sab,
            Some((None, "sab-key")),
        ))
        .await
        .expect("create the SABnzbd client");
    let collaborators = quiet_collaborators(&storage);

    movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
    // Five hours on: past the 4 h backoff the first refusal starts.
    movie_search_once(&collaborators, no_throttle(), || at(28_000)).await;
    // Eight hours on: past the backoff the second refusal doubles.
    movie_search_once(&collaborators, no_throttle(), || at(58_000)).await;

    let blocklisted: Vec<bool> = storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist reads")
        .into_iter()
        .map(|entry| entry.reason.ends_with("it ends before </nzb>"))
        .collect();
    let uploads: Vec<bool> = sab
        .received_requests()
        .await
        .expect("requests are recorded")
        .into_iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|upload| {
            upload
                .body
                .windows(AN_NZB.len())
                .any(|window| window == AN_NZB)
        })
        .collect();
    assert_eq!(
        (vec![true], vec![true]),
        (blocklisted, uploads),
        "the broken copy is blocklisted for its markup, and SABnzbd receives the good copy alone",
    );
    storage.close().await;
}

// The loop's release names its indexer, so a Usenet release whose link sits
// on another host than the indexer is still told from a torrent: without the
// label the link's host matches no indexer and it would be fetched as a
// `.torrent` and pushed to qBittorrent.
#[tokio::test]
async fn a_movie_loop_passes_over_a_usenet_release_whose_link_host_differs_from_its_indexer() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let link_host = unfetched_nzb_host().await;
    let link = format!(
        "http://localhost:{}/getnzb/1.nzb",
        link_host.address().port()
    );
    let indexer = tv_newznab_mock(ROUTED_RELEASE_TITLE, &link).await;
    seed_usenet_indexer(&storage, &indexer).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;

    assert_eq!(
        TickMetrics {
            considered: 1,
            rejected: 1,
            ..TickMetrics::default()
        },
        metrics,
        "the Usenet release no client takes is passed over, not grabbed",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    assert_eq!(
        Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
        storage
            .activity_events()
            .latest_search_outcome(&[cider_storage::ActivitySubject::Movie(movie_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome),
        "the search records that no client could take what it found",
    );
    // `link_host`'s `expect(0)` verifies on drop: the NZB was never fetched.
    storage.close().await;
}

async fn tick_over_one_release(imdb_attr: &str) -> TickMetrics {
    let TestStorage { storage, dir: _dir } = storage().await;
    let stored = ImdbId::try_from("tt6263850").expect("imdb id");
    seed_movie_with_imdb(&storage, Some(stored)).await;
    let indexer = MockServer::start().await;
    let body = feed(&[FeedItem {
        extra: imdb_attr.to_owned(),
        ..torznab_item(
            "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP",
            "magnet:?xt=urn:btih:dpwnamesakedeadbeefcafef00dba5eba11feedfa",
            2040,
        )
    }]);
    mount_search(&indexer, None, &body, None).await;
    seed_indexer(&storage, &indexer).await;
    let qbit = cider_test_support::mocks::qbittorrent_mock(
        "cider",
        "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP",
        "/dl",
    )
    .await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics = movie_search_once(&collaborators, no_throttle(), || at(10_000)).await;
    storage.close().await;
    metrics
}
