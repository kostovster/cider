#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::os::unix::fs::MetadataExt as _;

use jiff::SignedDuration;
use jiff::Timestamp;
use jiff::fmt::rfc2822;
use jiff::tz::TimeZone;

// The import pipeline gates a candidate on whether it could hold the movie's known runtime at a plausible bitrate.
const FIXTURE_MEDIA_BYTES: u64 = 700 * 1024 * 1024;

fn stage_feature_sized_media(path: &std::path::Path) {
    let file = std::fs::File::create(path).expect("create media fixture");
    file.set_len(FIXTURE_MEDIA_BYTES)
        .expect("size media fixture");
}

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cider_api::SearchMissingSummary;
use cider_common::base_url::BaseUrl;
use cider_common::settings_validation::EgressPolicy;
use cider_core::{
    GrabStatus, GrabTargetKind, ImdbId, Language, LanguageCode, LeafWant, MediaType,
    MovieHistoryKind, ProfileLanguage, QualityProfile, QualityTier, TmdbId, TrackerKind,
};
use cider_download::{
    CIDER_CATEGORY, DownloadClientAuthKind, DownloadClientKind, DownloadHandle, ReleaseUrl,
};
use cider_events::{BusConfig, EventBus};
use cider_import::{AddMovie, ImportError, SearchResult};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_search::AdapterCache;
use cider_search::ReleaseSearchView;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{
    BlocklistKind, ConsecutiveFailures, GrabTarget, GrabbedBy, MovieFilter, NewDownloadClient,
    NewGrab, NewMovie, NewMovieFile, Storage,
};
use cider_test_support::FakeDownloadClient;
use cider_test_support::file_grab_link::{FileTable, file_grab_links, forget_file_row};
use cider_test_support::media_files::LengthAnswer::{self, Stated};
use cider_test_support::mocks::{
    self, EMPTY_FEED, FeedItem, NzbgetEdit, QBIT_INFO_HASH, SabnzbdDelete, failing_newznab_mock,
    feed, mount_search, nzbget_capture, nzbget_client_row, nzbget_edits, nzbget_mock_serving,
    plex_mock, plex_refreshed_section_paths, sabnzbd_capture, sabnzbd_client_row, sabnzbd_deletes,
    sabnzbd_mock_serving, torznab_item, tv_newznab_mock,
};
use tempfile::TempDir;
use url::Url;
use wiremock::matchers;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{MovieCollaborators, movie_search_once, movie_want};
use crate::acquire::engine::due_for_recheck;
use crate::acquire::shared::test::{
    ALWAYS_BLOCKED_CLIENT_URL, Held, SOULSEEK_URL, held_response, qbit_adds, recorded_clients,
    seed_client,
};
use crate::acquire::strategy::TickMetrics;
use crate::acquire::test_support::{dialling_cache, no_throttle};
use crate::acquire::{ClientList, ClientRouter as _, StoredClients};
use crate::reconcile::dead_post::{self, DeadPosts};

// A feature-sized Matroska file whose header states a 100-minute length, so
// two of them are the same content to an upgrade.
fn stage_feature_sized_video(path: &Path) {
    let header =
        cider_test_support::media_files::mkv(Duration::from_mins(100)).expect("an mkv header");
    std::fs::write(path, header).expect("write media fixture");
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(FIXTURE_MEDIA_BYTES))
        .expect("size media fixture");
}

const QBIT_RELEASE: &str = "Test.Movie.2024.1080p.WEB-DL";

#[derive(Debug, PartialEq, Eq)]
struct MovieTake {
    grabbed: usize,
    adds: usize,
}

struct StoredMovieImport {
    storage: Storage,
    downloaded: PathBuf,
    // The inode of the job's file before the import, which a hardlinked landing keeps once the download's name is gone.
    downloaded_inode: u64,
    landed: PathBuf,
    _dirs: (TempDir, TempDir, TempDir),
}

impl StoredMovieImport {
    fn landed_as_a_hard_link(&self) -> bool {
        std::fs::metadata(&self.landed).is_ok_and(|landed| landed.ino() == self.downloaded_inode)
    }
}

async fn seed_movie(storage: &Storage) -> i64 {
    seed_movie_with_imdb(storage, None).await
}

async fn seed_movie_with_imdb(storage: &Storage, imdb_id: Option<ImdbId>) -> i64 {
    seed_movie_in(storage, imdb_id, ProfileLanguage::Any, None).await
}

async fn seed_movie_in(
    storage: &Storage,
    imdb_id: Option<ImdbId>,
    language: ProfileLanguage,
    original_language: Option<LanguageCode>,
) -> i64 {
    let placement = Placement::seed(
        storage,
        "/data/movies",
        QualityProfile {
            language,
            ..test_util::quality_profile(
                "Test",
                MediaType::Movies,
                &[QualityTier::WebDl1080p],
                QualityTier::WebDl1080p,
            )
        },
    )
    .await;
    let movie = storage
        .movies()
        .create(&NewMovie {
            imdb_id,
            original_language,
            year: Some(2024),
            runtime_minutes: Some(128),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(533_535, "Deadpool & Wolverine", placement)
        })
        .await
        .expect("create movie");
    movie.id
}

fn quiet_collaborators(storage: &Storage) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    Arc::new(MovieCollaborators::from_parts(
        storage.clone(),
        metadata,
        Arc::new(bus),
        dialling_cache(),
    ))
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

async fn seed_indexer(storage: &Storage, server: &MockServer) {
    seed_named_indexer(storage, "primary", server).await;
}

async fn seed_named_indexer(storage: &Storage, name: &str, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("indexer");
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
const UHD_COPY: &str = "Test.Movie.2024.2160p.WEB-DL.x265-GRP";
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

const fn movie_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Movie,
        id,
    }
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

// Acceptance (Search missing): the on-demand movie auto-grab returns
// `None` for an absent movie, and for a wanted movie whose indexer offers no
// usable release it reports `considered=1, grabbed=0` — driving the movie
// search-loop machinery, NOT the interactive fan-out that can hang.
#[tokio::test]
async fn search_missing_absent_movie_is_none() {
    use cider_api::MovieLibrary as _;
    let TestStorage { storage, dir: _dir } = storage().await;
    let collaborators = quiet_collaborators(&storage);
    let outcome = collaborators
        .search_missing(9_999, at(10_000))
        .await
        .expect("search-missing");
    assert!(outcome.is_none(), "an absent movie is a clean not-found");
    storage.close().await;
}

#[tokio::test]
async fn search_missing_wanted_movie_with_no_usable_release_grabs_nothing() {
    use cider_api::MovieLibrary as _;
    let TestStorage { storage, dir: _dir } = storage().await;
    let _id = seed_movie(&storage).await;
    // An unparseable release: the movie is wanted (considered) but no release
    // qualifies, so nothing is grabbed and no download client is even reached.
    let indexer = tv_newznab_mock(
        "Deadpool Wolverine bootleg no quality tokens",
        "magnet:?xt=urn:btih:dpwbootlegdeadbeefcafef00dba5eba11feedfa",
    )
    .await;
    seed_indexer(&storage, &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let summary = collaborators
        .search_missing(1, at(10_000))
        .await
        .expect("search-missing")
        .expect("the movie exists");

    assert_eq!(1, summary.considered, "the wanted movie was considered");
    assert_eq!(0, summary.grabbed, "no usable release, nothing grabbed");
    storage.close().await;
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

// The temp root lets the import pipeline hardlink the fixture file.
async fn seed_movie_rooted(storage: &Storage, root_path: &str) -> i64 {
    seed_movie_wanting(storage, root_path, &[QualityTier::WebDl1080p], Some(120)).await
}

async fn seed_movie_wanting(
    storage: &Storage,
    root_path: &str,
    tiers: &[QualityTier],
    runtime_minutes: Option<u16>,
) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile("Test", MediaType::Movies, tiers, QualityTier::WebDl1080p),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            runtime_minutes,
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id
}

fn removal_collaborators(storage: &Storage) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    let collaborators =
        MovieCollaborators::from_parts(storage.clone(), metadata, Arc::new(bus), dialling_cache());
    Arc::new(collaborators)
}

// The grab pins the match by id, so a dummy `.mkv` named for no title imports.
async fn import_movie() -> (
    cider_test_support::FakeDownloadClient,
    Storage,
    (TempDir, TempDir, TempDir),
) {
    let (client, storage, dirs) = stage_completed_movie().await;
    let collaborators = removal_collaborators(&storage);
    super::import_completed_with_client(&collaborators, 1, &client)
        .await
        .expect("import tick");
    (client, storage, dirs)
}

async fn removal_grab_status(storage: &Storage, external_id: &str) -> GrabStatus {
    storage
        .grab_history()
        .by_external_id(external_id)
        .await
        .expect("grab lookup")
        .expect("grab row")
        .status
}

#[tokio::test]
async fn a_tick_imports_while_another_import_loop_reads_its_queue() {
    let (client, storage, _dirs) = stage_completed_movie().await;
    let other_loop = storage.try_settled_grabs().expect("no grab is registering");

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");
    drop(other_loop);

    assert_eq!(
        GrabStatus::Imported,
        removal_grab_status(&storage, "hash-movie").await,
        "the movie loop imports on the tick the TV or music loop is also snapshotting",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_tick_imports_nothing_while_a_grab_is_registering() {
    let (client, storage, dirs) = stage_completed_movie().await;
    let registering = storage.grab_registration();

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");
    drop(registering);

    assert_eq!(
        (GrabStatus::Grabbed, 0, 0),
        (
            removal_grab_status(&storage, "hash-movie").await,
            client.removed().len(),
            std::fs::read_dir(dirs.0.path())
                .expect("library dir")
                .count(),
        ),
        "a tick that starts while a grab is registering defers: the grab stays open and nothing lands",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_tick_imports_nothing_when_a_grab_registers_during_its_queue_read() {
    let (client, storage, dirs) = stage_completed_movie().await;
    client.during_queue({
        let storage = storage.clone();
        move || async move { drop(storage.grab_registration()) }
    });

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");

    assert_eq!(
        (GrabStatus::Grabbed, 0, 0),
        (
            removal_grab_status(&storage, "hash-movie").await,
            client.removed().len(),
            std::fs::read_dir(dirs.0.path())
                .expect("library dir")
                .count(),
        ),
        "a grab that registers during the queue read voids it: the grab stays open and nothing lands",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_download_goes_to_its_open_grab_once_a_newer_one_was_taken_back() {
    let (client, storage, _dirs) = stage_completed_movie().await;
    let other = GrabTarget {
        kind: GrabTargetKind::Movie,
        id: 900,
    };
    test_util::seed_title(&storage, other).await;
    let newer = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-movie".to_owned()),
            media_target: Some(other),
            ..test_util::new_grab("rid-other", "Test Movie 2024", 200)
        })
        .await
        .expect("the newer grab");
    storage
        .grab_history()
        .fail_by_id(newer.id, "its request was taken back", 300)
        .await
        .expect("the newer grab ends");

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");

    let older = storage
        .grab_history()
        .list()
        .await
        .expect("the grabs")
        .into_iter()
        .find(|grab| grab.id != newer.id)
        .expect("the older grab");
    assert_eq!(
        (GrabStatus::Imported, 1),
        (older.status, client.removed().len()),
    );
    storage.close().await;
}

#[tokio::test]
async fn an_imported_movie_is_removed_from_its_client_with_its_files() {
    let (client, storage, _dirs) = import_movie().await;
    let removed = client.removed();
    assert_eq!(
        1,
        removed.len(),
        "exactly one removal for the imported movie"
    );
    assert_eq!("hash-movie", removed[0].0.external_id);
    assert!(
        removed[0].1,
        "removal must delete the files (delete_files=true)"
    );
    assert_eq!(
        GrabStatus::Imported,
        removal_grab_status(&storage, "hash-movie").await,
        "the grab flips to imported",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_whose_flip_fails_stays_on_its_client() {
    let (client, storage, _dirs) = stage_completed_movie().await;
    cider_test_support::fault::fail_updates(&storage, "grab_history").await;

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");

    assert_eq!(
        (Vec::new(), GrabStatus::Grabbed),
        (
            client.removed(),
            removal_grab_status(&storage, "hash-movie").await
        ),
        "a flip that did not commit removes nothing, so the reconciler never reads a \
             grabbed row whose download is gone",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_over_a_file_other_than_the_librarys_stays_grabbed_and_on_its_client() {
    // A second typed grab completes after the library's file of the movie
    // was replaced by other bytes: the pass conflicts, so the loop never
    // finalizes it.
    let (_first, storage, (_lib, _db, dl)) = import_movie().await;
    let movie_id = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
        .await
        .expect("read movie")
        .expect("movie row")
        .id;
    let held = storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("read files")
        .pop()
        .expect("the imported file")
        .path;
    std::fs::remove_file(&held).expect("unlink the library's hard link");
    std::fs::write(&held, b"other bytes").expect("the library holds other bytes");
    record_movie_grab(&storage, Some(movie_id), "hash-again").await;
    let client = FakeDownloadClient::new();
    client.add_completed(
        "hash-again",
        "Test Movie",
        dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
    );

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("second import tick");

    assert_eq!(
        (Vec::new(), GrabStatus::Grabbed),
        (
            client.removed(),
            removal_grab_status(&storage, "hash-again").await
        ),
        "a pass that conflicts with the library's file is not finalized: the download \
             stays on its client and its grab stays open",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grab_landing_a_movie_at_its_cutoff_unmonitors_it_once() {
    // The 1080p WEB-DL lands at the profile's 1080p cutoff, so the import
    // unmonitors the movie. The operator monitors it again, and the next
    // tick, which sees the completed download again (as when its removal
    // failed), leaves that choice alone: the grab is imported, so nothing
    // lands again.
    let (client, storage, (_lib, _db, dl)) = import_movie().await;
    client.add_completed(
        "hash-movie",
        "Test Movie",
        dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
    );
    let movie_id = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
        .await
        .expect("read movie")
        .expect("movie row")
        .id;
    let monitored = async |storage: &Storage| {
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("read movie")
            .expect("movie row")
            .movie
            .monitored
    };
    let after_import = monitored(&storage).await;
    storage
        .movies()
        .update(
            movie_id,
            &cider_storage::MovieUpdate {
                monitored: Some(true),
                ..cider_storage::MovieUpdate::default()
            },
        )
        .await
        .expect("the operator monitors it again");

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("second import tick");

    assert_eq!(
        (false, true),
        (after_import, monitored(&storage).await),
        "the landing import unmonitors the movie; a later tick does not undo the \
             operator's monitor",
    );
    storage.close().await;
}

// Distinct `tmdb`/`handle`/`title` per call so two ticks over one storage don't collide.
async fn import_movie_tick(
    storage: &Storage,
    collaborators: &Arc<MovieCollaborators>,
    root_id: i64,
    profile_id: i64,
    tmdb: u32,
    handle: &str,
    title: &str,
) -> (cider_test_support::FakeDownloadClient, TempDir) {
    let movie_id = storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            runtime_minutes: Some(120),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(
                tmdb,
                title,
                Placement {
                    root_folder_id: root_id,
                    quality_profile_id: profile_id,
                },
            )
        })
        .await
        .expect("create movie")
        .id;
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab(&format!("rid-{handle}"), &format!("{title} 2024"), 100)
        })
        .await
        .expect("grab");
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join(format!("{title}.2024.1080p.WEB-DL"));
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join(format!("{title}.2024.1080p.WEB-DL.mkv")));
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(handle, title, release);
    super::import_completed_with_client(collaborators, 1, &client)
        .await
        .expect("import tick");
    (client, dl)
}

// The live one-file SABnzbd job `history-one-file.json` reports completed.
const SAB_ONE_FILE_JOB: &str = "c56be3b3-99a4-4e63-8c5d-fe6737978b06";
// That job's file below SABnzbd's completed-downloads directory, as its `storage` names it.
const SAB_ONE_FILE: &str = "cider/Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP/\
                                Cider.Good.Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
// The handle of the job `history-success.json` reports a post-processing script moved (NZBID 20).
// An NZBGet handle is the job id and the first 16 hex characters of the
// SHA-256 of its `NZBFilename`.
const NZBGET_MOVED_JOB: &str = "20:f79a866b5ed3bf12";
// That job's file below NZBGet's `DestDir`, in the folder its `FinalDir` names.
const NZBGET_MOVED_FILE: &str = "cider-moved/Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP/\
                                     Cider.Moved.Movie.2024.1080p.WEB-DL.x264-GRP.mkv";
const LANDED_TEST_MOVIE: &str = "Test Movie (2024)/Test Movie (2024) WEBDL-1080p.mkv";

async fn import_usenet_movie(
    server: &MockServer,
    row: fn(&MockServer, &Path) -> NewDownloadClient,
    handle: &str,
    staged: &str,
) -> StoredMovieImport {
    let downloads = TempDir::new().expect("download dir");
    let nzb = ReleaseUrl::NzbFile {
        url: Url::parse("https://indexer.example/getnzb/1.nzb").expect("nzb url"),
        content: None,
    };
    import_stored_movie(
        &row(server, downloads.path()),
        &nzb,
        handle,
        staged,
        downloads,
    )
    .await
}

async fn import_stored_movie(
    client: &NewDownloadClient,
    release: &ReleaseUrl,
    handle: &str,
    staged: &str,
    downloads: TempDir,
) -> StoredMovieImport {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: db_dir,
    } = storage().await;
    let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    storage
        .download_clients()
        .create(client)
        .await
        .expect("store the download client");
    let routed = StoredClients::new(
        storage.clone(),
        cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
    )
    .route(release)
    .await
    .expect("the release routes to the stored client");
    storage
        .grab_history()
        .insert(&NewGrab {
            download_client: routed.id,
            external_id: Some(handle.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab("rid-stored", "Test Movie 2024", 100)
        })
        .await
        .expect("grab");
    let downloaded = downloads.path().join(staged);
    std::fs::create_dir_all(downloaded.parent().expect("a job folder")).expect("mkdir job folder");
    stage_feature_sized_media(&downloaded);
    let downloaded_inode = std::fs::metadata(&downloaded)
        .expect("the job's file is staged")
        .ino();

    super::import_completed_with_client(
        &removal_collaborators(&storage),
        routed.id,
        routed.client.as_ref(),
    )
    .await
    .expect("import tick");
    StoredMovieImport {
        storage,
        downloaded,
        downloaded_inode,
        landed: lib.path().join(LANDED_TEST_MOVIE),
        _dirs: (lib, db_dir, downloads),
    }
}

#[tokio::test]
async fn a_completed_one_file_sabnzbd_job_imports_its_movie() {
    // The live one-file job names its file itself as `storage`, in
    // SABnzbd's container; the stored path mapping finds it on the host.
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;

    let import =
        import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

    assert_eq!(
        (GrabStatus::Imported, true),
        (
            removal_grab_status(&import.storage, SAB_ONE_FILE_JOB).await,
            import.landed_as_a_hard_link(),
        ),
        "the grab is imported and the movie's file is a hard link of the job's file",
    );
    import.storage.close().await;
}

#[tokio::test]
async fn a_completed_nzbget_job_imports_its_movie() {
    // The captured job's post-processing script moved it out of its
    // `DestDir`; the import reads it where its `FinalDir` says it went.
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-downloading.json"),
        nzbget_capture("history-success.json"),
    )
    .await;

    let import = import_usenet_movie(
        &nzbget,
        nzbget_client_row,
        NZBGET_MOVED_JOB,
        NZBGET_MOVED_FILE,
    )
    .await;

    assert_eq!(
        (GrabStatus::Imported, true),
        (
            removal_grab_status(&import.storage, NZBGET_MOVED_JOB).await,
            import.landed_as_a_hard_link(),
        ),
        "the grab is imported and the movie's file is a hard link of the job's file",
    );
    import.storage.close().await;
}

#[tokio::test]
async fn an_imported_sabnzbd_job_leaves_its_client_with_its_completed_output() {
    // SABnzbd's history delete with `del_files=1` drops only its record and
    // the incomplete folder, so cider deletes the completed output itself;
    // the movie's file is a hard link, so the library keeps its bytes.
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;

    let import =
        import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

    let delete = |list: &str| SabnzbdDelete {
        list: list.to_owned(),
        job: SAB_ONE_FILE_JOB.to_owned(),
        delete_files: true,
    };
    assert_eq!(
        (vec![delete("queue"), delete("history")], false, true),
        (
            sabnzbd_deletes(&sab).await,
            import.downloaded.exists(),
            import.landed_as_a_hard_link(),
        ),
        "a queue delete that removes nothing, then a history delete of the imported job; \
             the job's file is gone from the downloads folder and the library's file stays",
    );
    import.storage.close().await;
}

#[tokio::test]
async fn a_removal_sabnzbd_refuses_leaves_the_movie_imported() {
    // The mock keeps listing the job after its history delete, as SABnzbd
    // does for a job it goes on post-processing; the adapter reads both
    // lists for the job and refuses the removal. The import stands.
    let sab = sabnzbd_mock_serving(
        sabnzbd_capture("queue-empty.json"),
        sabnzbd_capture("history-one-file.json"),
    )
    .await;

    let import =
        import_usenet_movie(&sab, sabnzbd_client_row, SAB_ONE_FILE_JOB, SAB_ONE_FILE).await;

    let delete = |list: &str| SabnzbdDelete {
        list: list.to_owned(),
        job: SAB_ONE_FILE_JOB.to_owned(),
        delete_files: true,
    };
    assert_eq!(
        (
            vec![delete("queue"), delete("history")],
            vec!["queue".to_owned(), "history".to_owned()],
            GrabStatus::Imported,
            true,
        ),
        (
            sabnzbd_deletes(&sab).await,
            sabnzbd_reads_of(&sab, SAB_ONE_FILE_JOB).await,
            removal_grab_status(&import.storage, SAB_ONE_FILE_JOB).await,
            import.landed_as_a_hard_link(),
        ),
        "both deletes are sent, both lists are read for the job and the history \
             still lists it, and the grab stays imported with the movie's file in place",
    );
    import.storage.close().await;
}

#[tokio::test]
async fn an_imported_nzbget_job_leaves_its_client_with_its_completed_output() {
    // NZBGet's `HistoryDelete` keeps a finished job's files, so cider
    // deletes the folder its script moved the job to; the movie's file is a
    // hard link, so the library keeps its bytes.
    let nzbget = nzbget_mock_serving(
        nzbget_capture("status-downloading.json"),
        nzbget_capture("listgroups-downloading.json"),
        nzbget_capture("history-success.json"),
    )
    .await;

    let import = import_usenet_movie(
        &nzbget,
        nzbget_client_row,
        NZBGET_MOVED_JOB,
        NZBGET_MOVED_FILE,
    )
    .await;

    assert_eq!(
        (
            vec![NzbgetEdit {
                command: "HistoryDelete".to_owned(),
                jobs: vec![20],
            }],
            GrabStatus::Imported,
            false,
            true,
        ),
        (
            nzbget_edits(&nzbget).await,
            removal_grab_status(&import.storage, NZBGET_MOVED_JOB).await,
            import.downloaded.exists(),
            import.landed_as_a_hard_link(),
        ),
        "the imported job's history row is deleted with its completed folder, the grab \
             stays imported and the movie's file stays in the library",
    );
    import.storage.close().await;
}

fn qbittorrent_row(server: &MockServer) -> NewDownloadClient {
    test_util::new_download_client("qbit", DownloadClientKind::Qbittorrent, &server.uri())
}

async fn qbit_deletes(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on for a qBittorrent mock")
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/delete")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

#[tokio::test]
async fn an_imported_movie_leaves_qbittorrent_with_its_files() {
    let downloads = TempDir::new().expect("download dir");
    let qbit = mocks::qbittorrent_mock_preloaded(
        CIDER_CATEGORY,
        QBIT_RELEASE,
        &downloads.path().join(QBIT_RELEASE).to_string_lossy(),
    )
    .await;
    Mock::given(matchers::method("POST"))
        .and(matchers::path("/api/v2/torrents/delete"))
        .and(matchers::body_string_contains("hashes="))
        .and(matchers::body_string_contains("deleteFiles="))
        .respond_with(ResponseTemplate::new(200))
        .mount(&qbit)
        .await;

    let import = import_stored_movie(
        &qbittorrent_row(&qbit),
        &ReleaseUrl::Magnet(format!("magnet:?xt=urn:btih:{QBIT_INFO_HASH}")),
        QBIT_INFO_HASH,
        &format!("{QBIT_RELEASE}/{QBIT_RELEASE}.mkv"),
        downloads,
    )
    .await;

    assert_eq!(
        (
            vec![format!("hashes={QBIT_INFO_HASH}&deleteFiles=true")],
            GrabStatus::Imported,
            true,
        ),
        (
            qbit_deletes(&qbit).await,
            removal_grab_status(&import.storage, QBIT_INFO_HASH).await,
            import.landed.exists(),
        ),
        "the imported torrent is deleted from qBittorrent with its files, and the movie \
             keeps its library file",
    );
    import.storage.close().await;
}

async fn sabnzbd_reads_of(server: &MockServer, nzo_id: &str) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording is on for a SABnzbd mock")
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(name, value)| name == "nzo_ids" && value == nzo_id)
        })
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(name, _value)| name == "mode")
                .map(|(_name, mode)| mode.into_owned())
        })
        .collect()
}

#[tokio::test]
async fn a_movie_download_links_its_file_to_the_landing_grab() {
    let from = Timestamp::now().as_second();
    let (_client, storage, _dirs) = import_movie().await;
    let to = Timestamp::now().as_second();
    let grab = grab_id_of(&storage, "hash-movie").await;

    assert_eq!(
        vec![(Some(grab), true)],
        movie_file_links(&storage, from, to).await,
        "the imported file's row records the grab it landed from, stamped at the tick",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_upgrade_links_the_new_file_to_the_upgrade_grab() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let movie_id = seed_upgradable_movie(&storage, &lib.path().to_string_lossy()).await;
    let collaborators = removal_collaborators(&storage);
    let (_first, _dl_720p) = land_movie_download(
        &storage,
        &collaborators,
        Some(movie_id),
        "hash-720p",
        "Test.Movie.2024.720p.WEB-DL",
    )
    .await;

    let from = Timestamp::now().as_second();
    let (_second, _dl_1080p) = land_movie_download(
        &storage,
        &collaborators,
        Some(movie_id),
        "hash-1080p",
        "Test.Movie.2024.1080p.WEB-DL",
    )
    .await;
    let to = Timestamp::now().as_second();
    let upgrade = grab_id_of(&storage, "hash-1080p").await;

    assert_eq!(
        vec![(Some(upgrade), true)],
        movie_file_links(&storage, from, to).await,
        "the upgrade replaces the 720p row with one linked to the grab that landed \
             the 1080p file",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_download_adopting_an_orphaned_file_links_it_to_that_grab() {
    // The landed file is still in the library but its row is gone; a second
    // grab of the same release finds it byte-identical and adopts it.
    let (_client, storage, (_lib, _db, dl)) = import_movie().await;
    let movie_id = storage
        .grab_history()
        .by_external_id("hash-movie")
        .await
        .expect("grab lookup")
        .and_then(|grab| grab.media_target)
        .expect("the movie-targeted grab")
        .id;
    for link in file_grab_links(&storage, FileTable::Movie).await {
        forget_file_row(&storage, FileTable::Movie, link.file_id).await;
    }
    let collaborators = removal_collaborators(&storage);
    record_movie_grab(&storage, Some(movie_id), "hash-again").await;
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(
        "hash-again",
        "Test Movie",
        dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
    );

    let from = Timestamp::now().as_second();
    super::import_completed_with_client(&collaborators, 1, &client)
        .await
        .expect("adoption tick");
    let to = Timestamp::now().as_second();
    let adopting = grab_id_of(&storage, "hash-again").await;

    assert_eq!(
        vec![(Some(adopting), true)],
        movie_file_links(&storage, from, to).await,
        "the adopted orphan's new row records the grab whose download adopted it",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_download_cider_never_grabbed_is_not_removed_after_its_import() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));
    let client = FakeDownloadClient::new();
    client.add_completed("hash-external", "Test Movie", release);
    let collaborators = removal_collaborators(&storage);
    super::import_completed_with_client(&collaborators, 1, &client)
        .await
        .expect("import tick");
    assert!(
        storage
            .grab_history()
            .by_external_id("hash-external")
            .await
            .expect("grab lookup")
            .is_none(),
        "no grab row backs this download",
    );
    assert!(
        lib.path().join(LANDED_TEST_MOVIE).exists(),
        "the untargeted download imported by title match",
    );
    assert_eq!(
        Vec::<(String, bool)>::new(),
        client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect::<Vec<_>>(),
        "a download no grab was taken for must not be removed from its client",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untargeted_movie_download_lands_unlinked_and_stays_on_its_client() {
    // A raw grab with no library target is not linked: the row
    // lands with no grab id even though a grab row exists for the handle.
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    let collaborators = removal_collaborators(&storage);

    let from = Timestamp::now().as_second();
    let (client, _dl) = land_movie_download(
        &storage,
        &collaborators,
        None,
        "hash-raw",
        "Test.Movie.2024.1080p.WEB-DL",
    )
    .await;
    let to = Timestamp::now().as_second();

    assert_eq!(
        (vec![(None, true)], Vec::new()),
        (movie_file_links(&storage, from, to).await, client.removed()),
        "a file landed from an untargeted grab is stored unlinked, and the download \
             stays on its client",
    );
    storage.close().await;
}

// Runs one movie import tick after the download client took the release and before the grab returns to record it.
struct TickAfterEnqueue<'a> {
    port: super::SearchPortAdapter<'a>,
    collaborators: &'a Arc<MovieCollaborators>,
    client: &'a cider_test_support::FakeDownloadClient,
    client_id: i64,
}

#[async_trait]
impl cider_import::MovieSearchPort for TickAfterEnqueue<'_> {
    async fn grab(
        &self,
        request: &cider_import::GrabRequest,
        now_unix: i64,
    ) -> Result<Option<String>, ImportError> {
        let handle = self.port.grab(request, now_unix).await?;
        super::import_completed_with_client(self.collaborators, self.client_id, self.client)
            .await
            .expect("import tick inside the grab");
        Ok(handle)
    }
}

#[tokio::test]
async fn a_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    let client_id = storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.168.1.10:8080",
        ))
        .await
        .expect("seed the enabled download client")
        .id;
    // The fake hands its first enqueue the handle `hash-1`.
    let (client, _dl) = stage_completed_download("hash-1");
    let collaborators = removal_collaborators(&storage);
    let adapter_cache = dialling_cache();
    let router = ClientList::qbittorrent(client_id, client.clone());
    let port = TickAfterEnqueue {
        port: super::SearchPortAdapter::new(&storage, &adapter_cache, &router),
        collaborators: &collaborators,
        client: &client,
        client_id,
    };
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    let service = cider_import::MovieService::new(&metadata, &storage, &port);
    let release = cider_import::SearchResult {
        release_id: "rid-fast".to_owned(),
        title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
        download_url: "magnet:?xt=urn:btih:fastfinish".to_owned(),
        size_bytes: 700 * 1024 * 1024,
        seeders: Some(10),
        score_total: 100,
        quality: "WEBDL-1080p".to_owned(),
        published_at: 1,
        tracker: None,
    };

    service
        .grab(movie_id, &release, GrabbedBy::Cider, Timestamp::now())
        .await
        .expect("grab");
    super::import_completed_with_client(&collaborators, client_id, &client)
        .await
        .expect("the next import tick");
    let grab = grab_id_of(&storage, "hash-1").await;

    assert_eq!(
        (vec![Some(grab)], GrabStatus::Imported),
        (
            file_grab_links(&storage, FileTable::Movie)
                .await
                .into_iter()
                .map(|link| link.grab_id)
                .collect::<Vec<_>>(),
            removal_grab_status(&storage, "hash-1").await,
        ),
        "the file lands linked to its grab, and the grab closes as imported",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_hand_picked_better_copy_replaces_the_held_file_whatever_its_content() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let movie_id = seed_upgradable_movie(&storage, &lib.path().to_string_lossy()).await;
    // Plain bytes state no length, so the held file is never the same content.
    let held = lib
        .path()
        .join("Test Movie (2024)/Test Movie (2024) WEBDL-720p.mkv");
    std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
    std::fs::write(&held, b"the held 720p copy").expect("write the held file");
    storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id,
            path: held.display().to_string(),
            size_bytes: 18,
            quality: QualityTier::WebDl720p,
            added_at: at(3_000),
            grab_id: None,
        })
        .await
        .expect("the held row");
    let client_id = storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.168.1.10:8080",
        ))
        .await
        .expect("seed the enabled download client")
        .id;
    // The fake hands its first enqueue the handle `hash-1`.
    let (client, _dl) = stage_completed_download("hash-1");
    let collaborators = removal_collaborators(&storage);
    let adapter_cache = dialling_cache();
    let router = ClientList::qbittorrent(client_id, client.clone());
    let port = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    let service = cider_import::MovieService::new(&metadata, &storage, &port);
    let release = SearchResult {
        release_id: "rid-picked".to_owned(),
        title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
        download_url: "magnet:?xt=urn:btih:pickedbyhand".to_owned(),
        size_bytes: 700 * 1024 * 1024,
        seeders: Some(10),
        score_total: 100,
        quality: "WEBDL-1080p".to_owned(),
        published_at: 1,
        tracker: None,
    };

    service
        .grab(
            movie_id,
            &release,
            GrabbedBy::Operator { episode_id: None },
            Timestamp::now(),
        )
        .await
        .expect("the operator's pick is grabbed");
    super::import_completed_with_client(&collaborators, client_id, &client)
        .await
        .expect("the import tick");
    let picked = grab_id_of(&storage, "hash-1").await;
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");

    assert_eq!(
        (
            vec![(QualityTier::WebDl1080p, Some(picked))],
            false,
            Some(MovieHistoryKind::Upgraded),
            GrabStatus::Imported,
        ),
        (
            storage
                .movie_files()
                .by_movie(movie_id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| (file.quality, file.grab_id))
                .collect::<Vec<_>>(),
            held.exists(),
            history
                .iter()
                .max_by_key(|row| (row.created_at, row.id))
                .map(|row| row.event),
            removal_grab_status(&storage, "hash-1").await,
        ),
        "a hand-picked better copy replaces the held file it holds other content than, \
             and the grab closes as imported",
    );
    storage.close().await;
}

const FOUR_K_ORDER: [QualityTier; 4] = [
    QualityTier::WebDl2160p,
    QualityTier::BluRay1080p,
    QualityTier::WebDl1080p,
    QualityTier::WebDl720p,
];

// Production's movie profile: upgrades on, up to its 4K cutoff.
async fn seed_four_k_movie(storage: &Storage, root_path: &str) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile(
            "4K",
            MediaType::Movies,
            &FOUR_K_ORDER,
            QualityTier::WebDl2160p,
        ),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id
}

// A file of `tier` the movie holds on disk, named as the import names it.
async fn hold_file(storage: &Storage, lib: &Path, movie_id: i64, tier: QualityTier) -> PathBuf {
    hold_file_as(storage, lib, movie_id, tier, "mkv").await
}

async fn hold_file_as(
    storage: &Storage,
    lib: &Path,
    movie_id: i64,
    tier: QualityTier,
    extension: &str,
) -> PathBuf {
    let name = format!("Test Movie (2024)/Test Movie (2024) {tier:?}.{extension}");
    let held = lib.join(name);
    std::fs::create_dir_all(held.parent().expect("a folder")).expect("mkdir");
    std::fs::write(&held, b"the held copy").expect("write the held file");
    storage
        .movie_files()
        .insert(&NewMovieFile {
            movie_id,
            path: held.display().to_string(),
            size_bytes: 13,
            quality: tier,
            added_at: at(3_000),
            grab_id: None,
        })
        .await
        .expect("the held row");
    held
}

async fn held_tiers(storage: &Storage, movie_id: i64) -> Vec<QualityTier> {
    storage
        .movie_files()
        .by_movie(movie_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.quality)
        .collect()
}

fn removed_handles(client: &FakeDownloadClient) -> Vec<(String, bool)> {
    client
        .removed()
        .into_iter()
        .map(|(handle, delete_files)| (handle.external_id, delete_files))
        .collect()
}

#[tokio::test]
async fn a_claimed_movie_download_no_better_than_its_file_ends_imported_and_leaves_its_client() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    let held = hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    record_movie_grab(&storage, Some(movie_id), "hash-hd").await;
    let (client, _dl) = stage_completed_download("hash-hd");

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("the import tick");

    assert_eq!(
        (
            GrabStatus::Imported,
            vec![("hash-hd".to_owned(), true)],
            vec![QualityTier::BluRay1080p],
            true,
        ),
        (
            removal_grab_status(&storage, "hash-hd").await,
            removed_handles(&client),
            held_tiers(&storage, movie_id).await,
            held.exists(),
        ),
        "a WEB-DL 1080p download over a held Blu-ray 1080p ends its grab as imported and \
             leaves its client, the held file and row as they were",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_hand_picked_copy_replaces_a_better_file_at_the_cutoff() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_four_k_movie(&storage, &lib.path().to_string_lossy()).await;
    let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl2160p).await;
    let client_id = storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "http://192.168.1.10:8080",
        ))
        .await
        .expect("seed the enabled download client")
        .id;
    // The fake hands its first enqueue the handle `hash-1`.
    let (client, _dl) = stage_completed_download("hash-1");
    let adapter_cache = dialling_cache();
    let router = ClientList::qbittorrent(client_id, client.clone());
    let port = super::SearchPortAdapter::new(&storage, &adapter_cache, &router);
    let metadata = TmdbProvider::create(TmdbConfig::new("test-key".to_owned()).expect("config"))
        .expect("provider");
    let release = SearchResult {
        release_id: "rid-picked".to_owned(),
        title: "Test.Movie.2024.1080p.WEB-DL".to_owned(),
        download_url: "magnet:?xt=urn:btih:pickedbyhand".to_owned(),
        size_bytes: 700 * 1024 * 1024,
        seeders: Some(10),
        score_total: 100,
        quality: "WEBDL-1080p".to_owned(),
        published_at: 1,
        tracker: None,
    };

    cider_import::MovieService::new(&metadata, &storage, &port)
        .grab(
            movie_id,
            &release,
            GrabbedBy::Operator { episode_id: None },
            Timestamp::now(),
        )
        .await
        .expect("the operator's pick is grabbed");
    super::import_completed_with_client(&removal_collaborators(&storage), client_id, &client)
        .await
        .expect("the import tick");

    assert_eq!(
        (
            GrabStatus::Imported,
            vec![("hash-1".to_owned(), true)],
            vec![QualityTier::WebDl1080p],
            false,
        ),
        (
            removal_grab_status(&storage, "hash-1").await,
            removed_handles(&client),
            held_tiers(&storage, movie_id).await,
            held.exists(),
        ),
        "a hand-picked 1080p copy replaces the movie's 2160p file at its cutoff, its grab \
             ends as imported and its download leaves the client",
    );
    storage.close().await;
}

fn stage_completed_download(handle: &str) -> (cider_test_support::FakeDownloadClient, TempDir) {
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(handle, "Test Movie", release);
    (client, dl)
}

async fn skip_over_a_deleted_movie() -> (Storage, cider_storage::GrabRecord, TempDir) {
    let TestStorage {
        storage,
        dir: db_dir,
    } = storage().await;
    let movie_id = seed_movie_rooted(&storage, "/data/movies-a").await;
    record_movie_grab(&storage, Some(movie_id), "hash-gone").await;
    let claimed = crate::acquire::ClaimedGrab {
        target_id: movie_id,
        record: storage
            .grab_history()
            .by_external_id("hash-gone")
            .await
            .expect("grab lookup")
            .expect("grab row"),
    };
    storage
        .movies()
        .delete(movie_id)
        .await
        .expect("delete movie");

    super::handle_failed_import(
        &storage,
        &FakeDownloadClient::new(),
        Some(&claimed),
        "hash-gone",
        cider_import::ImportError::MovieNotFound { id: movie_id },
        Timestamp::now(),
    )
    .await;
    let grab = storage
        .grab_history()
        .by_external_id("hash-gone")
        .await
        .expect("grab lookup")
        .expect("grab row");
    (storage, grab, db_dir)
}

#[tokio::test]
async fn a_claimed_grab_whose_movie_was_deleted_stays_retired_without_blocklisting() {
    // The claim pins the movie by id; with the movie deleted the import
    // answers MovieNotFound. The delete already retired the grab, so the
    // loop leaves it failed, naming no title, with nothing blocklisted.
    let (storage, grab, _dir) = skip_over_a_deleted_movie().await;
    let blocklist = storage.blocklist().list().await.expect("blocklist");

    assert_eq!(
        (GrabStatus::Failed, None, true),
        (grab.status, grab.media_target, blocklist.is_empty(),),
        "the grab stays failed and names no title, and nothing is blocklisted",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_deleted_movie_skip_keeps_the_title_delete_reason() {
    // The loop writes nothing over the delete's retirement.
    let (storage, grab, _dir) = skip_over_a_deleted_movie().await;

    assert_eq!(
        Some("its library title was deleted"),
        grab.failure_reason.as_deref(),
        "the grab keeps the title delete's reason",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_stale_deleted_movie_claim_writes_nothing_against_the_movie_that_took_the_id() {
    // The loop's claim was read before the import. A movie delete landing
    // after that read retires the grab itself, and the next movie added
    // takes the freed id: nothing the loop does with the stale claim may
    // land on that newcomer.
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let movie_id = seed_movie_rooted(&storage, "/data/movies-a").await;
    record_movie_grab(&storage, Some(movie_id), "hash-stale").await;
    let claimed = crate::acquire::ClaimedGrab {
        target_id: movie_id,
        record: storage
            .grab_history()
            .by_external_id("hash-stale")
            .await
            .expect("grab lookup")
            .expect("grab row"),
    };
    storage
        .movies()
        .delete(movie_id)
        .await
        .expect("delete movie");
    let newcomer = seed_movie_rooted(&storage, "/data/movies-b").await;
    assert_eq!(movie_id, newcomer, "the freed id is reused");

    super::handle_failed_import(
        &storage,
        &FakeDownloadClient::new(),
        Some(&claimed),
        "hash-stale",
        cider_import::ImportError::MovieNotFound { id: movie_id },
        Timestamp::now(),
    )
    .await;

    assert!(
        storage
            .movie_history()
            .by_movie(newcomer)
            .await
            .expect("history")
            .is_empty(),
        "the stale claim writes no Failed row against the newcomer",
    );
    storage.close().await;
}

async fn import_with_a_dangling(
    table: &'static str,
) -> (
    Option<&'static str>,
    GrabStatus,
    Vec<(DownloadHandle, bool)>,
) {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    let movie = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("movie lookup")
        .expect("the seeded movie")
        .movie;
    let referenced = if table == "quality_profiles" {
        movie.quality_profile_id
    } else {
        movie.root_folder_id
    };
    record_movie_grab(&storage, Some(movie_id), "hash-dangling").await;
    cider_test_support::delete_ignoring_foreign_keys(&storage, table, referenced).await;
    let (client, _dl) = stage_completed_download("hash-dangling");
    let collaborators = removal_collaborators(&storage);

    let err = cider_import::pipeline::ImportPipeline::new(
        &storage,
        &collaborators.events,
        &[],
        collaborators.adoptions.clone(),
    )
    .on_download_complete(
        &client,
        "hash-dangling",
        &cider_import::pipeline::MatchHint {
            movie_id: Some(movie_id),
            grab_id: None,
        },
        Timestamp::now(),
    )
    .await
    .expect_err("an import with a dangling reference fails");
    let kind = match err {
        cider_import::ImportError::InvalidReference { kind, .. } => Some(kind),
        _ => None,
    };
    super::import_completed_with_client(&collaborators, 1, &client)
        .await
        .expect("import tick");
    let status = storage
        .grab_history()
        .by_external_id("hash-dangling")
        .await
        .expect("grab lookup")
        .expect("grab row")
        .status;
    storage.close().await;
    (kind, status, client.removed())
}

#[tokio::test]
async fn a_movie_whose_quality_profile_is_gone_is_an_invalid_reference_left_open() {
    // MovieNotFound also named a missing quality profile, so "the movie is
    // gone" could not be read off it. A missing profile is an operator-fixable
    // reference: the grab stays open until it is fixed.
    assert_eq!(
        (Some("quality_profile"), GrabStatus::Grabbed, Vec::new()),
        import_with_a_dangling("quality_profiles").await,
        "a movie whose quality profile is gone fails as an invalid quality_profile \
             reference, its grab stays open and its download stays on the client",
    );
}

#[tokio::test]
async fn a_movie_whose_root_folder_is_gone_is_an_invalid_reference_left_open() {
    assert_eq!(
        (Some("root_folder"), GrabStatus::Grabbed, Vec::new()),
        import_with_a_dangling("root_folders").await,
        "a movie whose root folder is gone fails as an invalid root_folder reference, its \
             grab stays open and its download stays on the client",
    );
}

// No runtime, so any fixture size is plausible.
async fn seed_upgradable_movie(storage: &Storage, root_path: &str) -> i64 {
    let placement = Placement::seed(
        storage,
        root_path,
        test_util::quality_profile(
            "Upgradable",
            MediaType::Movies,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id
}

async fn record_movie_grab(storage: &Storage, movie_id: Option<i64>, handle: &str) {
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.to_owned()),
            media_target: movie_id.map(|id| GrabTarget {
                kind: GrabTargetKind::Movie,
                id,
            }),
            ..test_util::new_grab(&format!("rid-{handle}"), "Test Movie 2024", 100)
        })
        .await
        .expect("grab");
}

async fn land_movie_download(
    storage: &Storage,
    collaborators: &Arc<MovieCollaborators>,
    movie_id: Option<i64>,
    handle: &str,
    release: &str,
) -> (cider_test_support::FakeDownloadClient, TempDir) {
    record_movie_grab(storage, movie_id, handle).await;
    let dl = TempDir::new().expect("download dir");
    let release_dir = dl.path().join(release);
    std::fs::create_dir_all(&release_dir).expect("mkdir release");
    stage_feature_sized_video(&release_dir.join(format!("{release}.mkv")));
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed(handle, "Test Movie", release_dir);
    super::import_completed_with_client(collaborators, 1, &client)
        .await
        .expect("import tick");
    (client, dl)
}

async fn grab_id_of(storage: &Storage, handle: &str) -> i64 {
    storage
        .grab_history()
        .by_external_id(handle)
        .await
        .expect("grab lookup")
        .expect("grab row")
        .id
}

async fn movie_file_links(storage: &Storage, from: i64, to: i64) -> Vec<(Option<i64>, bool)> {
    file_grab_links(storage, FileTable::Movie)
        .await
        .into_iter()
        .map(|link| (link.grab_id, (from..=to).contains(&link.stamped_at)))
        .collect()
}

// The movies section the test Plex client carries.
const MOVIES_SECTION: &str = "7";

// The bundle refreshes the movies section of the Plex client it was built
// with, the one boot builds from the settings row.
#[tokio::test]
async fn an_import_refreshes_the_movies_section_its_plex_client_carries() {
    let server = plex_mock().await;
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let collaborators =
        plex_wired_collaborators(&storage, &plex_block(&server, Some(MOVIES_SECTION)));

    let (_lib, _dl) = import_one_movie(&storage, &collaborators, "hash-plex").await;

    assert_eq!(
        vec![format!("/library/sections/{MOVIES_SECTION}/refresh")],
        plex_refreshed_section_paths(&server).await,
        "the import refreshes the movies section of the bundle's Plex client",
    );
    storage.close().await;
}

fn plex_block(server: &MockServer, movies_section: Option<&str>) -> crate::config::PlexBlock {
    crate::config::PlexBlock {
        url: Some(server.uri()),
        token: Some(cider_common::config::SecretString::new(
            "boot-token".to_owned(),
        )),
        movies_section: movies_section.map(str::to_owned),
        series_section: None,
        music_section: None,
    }
}

// Movie collaborators built the way the composition root builds them at
// boot, from a config carrying a TMDB key (never called by an import) and
// the Plex client of the given Plex block.
fn plex_wired_collaborators(
    storage: &Storage,
    plex: &crate::config::PlexBlock,
) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let mut config = crate::config::CiderdConfig::default();
    config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
        "test-key".to_owned(),
    ));
    let live_plex = super::build_plex(plex, super::EgressPolicy::new(true))
        .expect("the boot Plex block builds")
        .map(Arc::new);
    let collaborators = MovieCollaborators::build(
        storage.clone(),
        crate::movies::build_tmdb(&config.metadata.tmdb)
            .expect("the TMDB block builds")
            .map(Arc::new)
            .expect("a TMDB key builds the provider"),
        Arc::new(bus),
        dialling_cache(),
        live_plex,
        None,
        cider_import::AdoptionLock::default(),
    );
    Arc::new(collaborators.measured_by_the_stand_in())
}

// The bundle's Jellyfin client reaches the import, so a landed movie asks
// Jellyfin to rescan its movies library and nothing else.
#[tokio::test]
async fn an_import_with_a_live_jellyfin_client_refreshes_its_movies_library() {
    let server = cider_test_support::mocks::jellyfin_mock().await;
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let mut config = crate::config::CiderdConfig::default();
    config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
        "test-key".to_owned(),
    ));
    let collaborators = MovieCollaborators::build(
        storage.clone(),
        crate::movies::build_tmdb(&config.metadata.tmdb)
            .expect("the TMDB block builds")
            .map(Arc::new)
            .expect("a TMDB key builds the provider"),
        Arc::new(bus),
        dialling_cache(),
        None,
        live_jellyfin(&server),
        cider_import::AdoptionLock::default(),
    );
    let collaborators = Arc::new(collaborators.measured_by_the_stand_in());

    let (_lib, _dl) = import_one_movie(&storage, &collaborators, "hash-jellyfin").await;
    assert_eq!(
        GrabStatus::Imported,
        removal_grab_status(&storage, "hash-jellyfin").await,
        "precondition: the import landed the movie, so a refresh was due",
    );

    assert_eq!(
        vec![format!(
            "/Items/{}/Refresh",
            cider_test_support::mocks::JELLYFIN_MOVIES_ITEM_ID
        )],
        cider_test_support::mocks::jellyfin_refreshed_item_paths(&server).await,
        "the import refreshes the Jellyfin movies library once",
    );
    storage.close().await;
}

fn live_jellyfin(server: &MockServer) -> Option<Arc<cider_mediaserver::JellyfinClient>> {
    super::build_jellyfin(
        &crate::config::JellyfinBlock {
            url: Some(server.uri()),
            api_key: Some(cider_common::config::SecretString::new(
                cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
            )),
        },
        super::EgressPolicy::new(true),
    )
    .expect("the Jellyfin block builds")
    .map(Arc::new)
}

async fn import_one_movie(
    storage: &Storage,
    collaborators: &Arc<MovieCollaborators>,
    handle: &str,
) -> (TempDir, TempDir) {
    let lib = TempDir::new().expect("library dir");
    let placement = Placement::seed(
        storage,
        &lib.path().to_string_lossy(),
        test_util::quality_profile(
            "Test",
            MediaType::Movies,
            &[QualityTier::WebDl1080p],
            QualityTier::WebDl1080p,
        ),
    )
    .await;
    let (_client, dl) = import_movie_tick(
        storage,
        collaborators,
        placement.root_folder_id,
        placement.quality_profile_id,
        603,
        handle,
        "Relocated",
    )
    .await;
    (lib, dl)
}

// A minimal subscriber recording each event's level + message, so a test can assert the level an import-loop skip logs at without a tracing-capture dependency.
#[derive(Clone, Default)]
struct EventRecorder {
    events: Arc<std::sync::Mutex<Vec<(tracing::Level, String)>>>,
}

impl EventRecorder {
    fn messages_at(&self, level: tracing::Level) -> Vec<String> {
        self.events
            .lock()
            .expect("recorder lock")
            .iter()
            .filter(|(lvl, _)| *lvl == level)
            .map(|(_, msg)| msg.clone())
            .collect()
    }
}

struct MessageVisitor {
    message: String,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for EventRecorder {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor {
            message: String::new(),
        };
        event.record(&mut visitor);
        self.events
            .lock()
            .expect("recorder lock")
            .push((*event.metadata().level(), visitor.message));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

// Serialized via `cargo xtask test:serial`: it installs a thread-local subscriber while tracing caches callsite interest globally.
#[ignore = "installs a thread-local subscriber: tracing's callsite-interest cache is global, so a sibling test hitting the same import-loop callsite with no subscriber gets it cached as uninteresting and the event is never emitted. Runs serialized via `cargo xtask test:serial`."]
#[tokio::test]
async fn untargeted_download_matching_no_movie_logs_a_debug_skip_not_a_warn() {
    let TestStorage {
        storage,
        dir: _db_dir,
    } = storage().await;
    let collaborators = removal_collaborators(&storage);

    // No grab-history row means loop_claim yields an untargeted claim, so
    // the movie loop processes it via its own title match. The download
    // carries a real video file, so it is not a NoMediaFile skip: the
    // pipeline finds no matching library movie and returns NoMovieMatch.
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Breaking.Bad.S03E07.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join("Breaking.Bad.S03E07.1080p.WEB-DL.mkv"));
    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed("hash-tv", "Breaking Bad S03E07", release);

    let recorder = EventRecorder::default();
    {
        let _guard = tracing::subscriber::set_default(recorder.clone());
        super::import_completed_with_client(&collaborators, 1, &client)
            .await
            .expect("import tick");
    }

    assert!(
        recorder
            .messages_at(tracing::Level::WARN)
            .iter()
            .all(|msg| !msg.contains("could not import a completed download")),
        "an expected cross-type skip must not WARN; got warnings: {:?}",
        recorder.messages_at(tracing::Level::WARN),
    );
    assert!(
        recorder
            .messages_at(tracing::Level::DEBUG)
            .iter()
            .any(|msg| msg.contains("skipped a completed download it does not own")),
        "the skip must be logged at debug; got debug events: {:?}",
        recorder.messages_at(tracing::Level::DEBUG),
    );

    storage.close().await;
}

const ROUTED_RELEASE_TITLE: &str = "Deadpool.Wolverine.2024.1080p.WEB-DL.x264-GROUP";
// Its `btih` is no info-hash, so the grab adds it without asking qBittorrent for it first.
const ROUTED_MAGNET: &str = "magnet:?xt=urn:btih:fightclubdeadbeef";

fn routed_release(download_url: &str) -> SearchResult {
    SearchResult {
        release_id: "rid-routed".to_owned(),
        title: ROUTED_RELEASE_TITLE.to_owned(),
        download_url: download_url.to_owned(),
        size_bytes: 900_000_000,
        seeders: Some(80),
        score_total: 0,
        quality: "WebDl1080p".to_owned(),
        published_at: 0,
        tracker: Some("primary".to_owned()),
    }
}

async fn manual_grab(
    collaborators: &MovieCollaborators,
    movie_id: i64,
    download_url: &str,
) -> Result<Option<String>, ImportError> {
    cider_api::MovieLibrary::grab(
        collaborators,
        movie_id,
        &routed_release(download_url),
        at(10_000),
    )
    .await
}

#[tokio::test]
async fn a_movie_grab_routes_past_a_lower_id_soulseek_client_to_qbittorrent() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the magnet routes to the qBittorrent client");

    assert_eq!(
        Some(QBIT_INFO_HASH.to_owned()),
        handle,
        "the grab returns the handle qBittorrent reported",
    );
    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
    assert_eq!(
        vec![qbit_id],
        recorded_clients(&storage).await,
        "the grab row names the client that took the release",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_with_only_a_soulseek_client_is_a_400_and_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
    let collaborators = quiet_collaborators(&storage);

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("no enabled client accepts a magnet");

    assert!(
        matches!(&err, ImportError::NoCapableClient { detail }
            if detail == "no enabled download client can service this release: a magnet / \
                              .torrent release needs an enabled qBittorrent download client"),
        "the grab names the client it needs, got {err:?}",
    );
    assert_eq!(
        Vec::<i64>::new(),
        recorded_clients(&storage).await,
        "no grab row is recorded",
    );
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(
        history
            .iter()
            .all(|row| row.event != MovieHistoryKind::Grabbed),
        "nothing was recorded as grabbed",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_copy_already_downloading_for_its_movie_is_refused_at_a_second_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the first grab goes to qBittorrent");

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("the copy is already downloading for the movie");

    assert!(
        matches!(err, ImportError::AlreadyDownloading),
        "the second grab is refused as already downloading, got {err:?}",
    );
    assert_eq!(
        (1, vec![qbit_id]),
        (qbit_adds(&qbit).await, recorded_clients(&storage).await),
        "qBittorrent got one push and one grab row is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_grab_for_a_missing_movie_is_not_found_not_already_downloading() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect("the copy is open for the seeded movie");
    let missing = movie_id + 999;

    let err = manual_grab(&collaborators, missing, ROUTED_MAGNET)
        .await
        .expect_err("no movie has that id");

    assert!(
        matches!(err, ImportError::MovieNotFound { id } if id == missing),
        "a grab for a missing movie answers not found, got {err:?}",
    );
    storage.close().await;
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
async fn a_movie_grab_whose_lowest_capable_client_is_egress_blocked_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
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

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
        (handle, recorded_clients(&storage).await),
        "the grab passes over the blocked client and lands on the next qBittorrent",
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
async fn a_movie_grab_whose_lowest_capable_client_cannot_be_built_lands_on_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    storage
        .download_clients()
        .create(&NewDownloadClient {
            // Password mode with no username or password does not build.
            auth_kind: DownloadClientAuthKind::Password,
            ..test_util::new_download_client(
                "qbit with no login",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8090",
            )
        })
        .await
        .expect("store the client that does not build");
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let handle = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .map_err(|err| err.to_string());

    assert_eq!(
        (Ok(Some(QBIT_INFO_HASH.to_owned())), vec![qbit_id]),
        (handle, recorded_clients(&storage).await),
        "the grab passes over the client that does not build",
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
        storage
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

#[tokio::test]
async fn the_movie_import_loop_does_not_poll_a_soulseek_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slskd = MockServer::start().await;
    seed_client(&storage, DownloadClientKind::Soulseek, &slskd.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let mut carry = ();
    for client in crate::acquire::import_loop::ImportLeg::clients(&collaborators)
        .await
        .expect("the enabled clients")
    {
        crate::acquire::import_loop::ImportLeg::import_client(
            &collaborators,
            client.id,
            client.client.as_ref(),
            &mut carry,
        )
        .await
        .expect("import tick");
    }

    assert_eq!(
        0,
        slskd.received_requests().await.unwrap_or_default().len(),
        "Soulseek carries no movie download, so the movie import tick never asks slskd",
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

#[tokio::test]
async fn a_claimed_movie_download_holding_only_an_archive_retires_its_grab() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    record_movie_grab(&storage, Some(movie_id), "hash-rar").await;

    let _dl = tick_over_one_file(&storage, "hash-rar", "test.movie.2024.1080p.web-dl.rar").await;

    assert_eq!(
        (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
        grab_verdict(&storage, "hash-rar").await,
        "a download the import can never use is retired and its release blocklisted, not left open forever",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_claimed_movie_download_too_small_for_its_runtime_retires_its_grab() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let movie_id = seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    record_movie_grab(&storage, Some(movie_id), "hash-tiny").await;

    let _dl = tick_over_one_file(&storage, "hash-tiny", "Test.Movie.2024.1080p.WEB-DL.mkv").await;

    assert_eq!(
        (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
        grab_verdict(&storage, "hash-tiny").await,
        "a 1080p file far below the movie's two hours is not the movie: its grab retires and the release is blocklisted",
    );
    storage.close().await;
}

const COPY_HANDLE: &str = "hash-copy";
const TWO_HOURS: LengthAnswer = Stated(Duration::from_hours(2));

// A movie holding a 720p file, and the completed download of a
// 1080p copy that would replace it.
struct StagedCopy {
    storage: Storage,
    movie_id: i64,
    held: PathBuf,
    copy: PathBuf,
    client: FakeDownloadClient,
    _dirs: [TempDir; 3],
}

#[derive(Debug, PartialEq, Eq)]
struct CopyVerdict {
    grab: (GrabStatus, Option<BlocklistKind>),
    reason: Option<String>,
    holds: Vec<QualityTier>,
}

impl StagedCopy {
    async fn stage(
        runtime_minutes: Option<u16>,
        held_answers: LengthAnswer,
        copy_answers: LengthAnswer,
    ) -> Self {
        let lib = TempDir::new().expect("library dir");
        let TestStorage { storage, dir: db } = storage().await;
        let root_path = lib.path().to_string_lossy();
        let tiers = [QualityTier::WebDl1080p, QualityTier::WebDl720p];
        let movie_id = seed_movie_wanting(&storage, &root_path, &tiers, runtime_minutes).await;
        let held = hold_file(&storage, lib.path(), movie_id, QualityTier::WebDl720p).await;
        std::fs::write(&held, held_answers.file_end()).expect("write the held file");
        record_movie_grab(&storage, Some(movie_id), COPY_HANDLE).await;
        let (client, dl) = stage_completed_download(COPY_HANDLE);
        let staged = Self {
            storage,
            movie_id,
            held,
            copy: dl
                .path()
                .join("Test.Movie.2024.1080p.WEB-DL/Test.Movie.2024.1080p.WEB-DL.mkv"),
            client,
            _dirs: [lib, db, dl],
        };
        staged.copy_answers(copy_answers);
        staged
    }

    fn copy_answers(&self, answer: LengthAnswer) {
        OpenOptions::new()
            .append(true)
            .open(&self.copy)
            .and_then(|mut file| std::io::Write::write_all(&mut file, answer.file_end().as_bytes()))
            .expect("end the copy with its answer");
    }

    async fn tick(&self) -> CopyVerdict {
        super::import_completed_with_client(&removal_collaborators(&self.storage), 1, &self.client)
            .await
            .expect("import tick");
        let holds = held_tiers(&self.storage, self.movie_id).await;
        assert_eq!(
            holds.contains(&QualityTier::WebDl720p),
            self.held.exists(),
            "the held file is on disk for as long as it is recorded",
        );
        let reason = self
            .storage
            .grab_history()
            .by_external_id(COPY_HANDLE)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .failure_reason;
        CopyVerdict {
            grab: grab_verdict(&self.storage, COPY_HANDLE).await,
            reason,
            holds,
        }
    }
}

#[tokio::test]
async fn a_claimed_movie_download_far_shorter_than_its_runtime_retires_its_grab() {
    let staged = StagedCopy::stage(Some(120), TWO_HOURS, Stated(Duration::from_mins(6))).await;

    let verdict = staged.tick().await;

    assert_eq!(
        CopyVerdict {
            grab: (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
            reason: Some("completed download's video is only 6 of 120 minutes long".to_owned()),
            holds: vec![QualityTier::WebDl720p],
        },
        verdict,
        "the grab retires with its reason, its release is blocklisted, the held file stays",
    );
    staged.storage.close().await;
}

#[tokio::test]
async fn a_copy_refused_for_the_held_movie_file_blocklists_its_release_for_a_while() {
    let staged = StagedCopy::stage(None, LengthAnswer::Unstated, TWO_HOURS).await;

    let verdict = staged.tick().await;

    assert_eq!(
        CopyVerdict {
            grab: (GrabStatus::Failed, Some(BlocklistKind::Temporary)),
            reason: Some(
                "the file in the library states no length cider can read, so it was not \
                     replaced"
                    .to_owned()
            ),
            holds: vec![QualityTier::WebDl720p],
        },
        verdict,
        "the release is not at fault for a held file of unknown length",
    );
    let failures = staged
        .storage
        .movie_history()
        .consecutive_failures(staged.movie_id)
        .await
        .expect("the movie's failure streak");
    assert_ne!(
        ConsecutiveFailures::none(),
        failures,
        "the refusal counts for the backoff, which spaces the next searches",
    );
    staged.storage.close().await;
}

#[tokio::test]
async fn a_movie_download_cider_could_not_ask_for_its_length_waits_for_the_next_tick() {
    let staged = StagedCopy::stage(Some(120), TWO_HOURS, LengthAnswer::Fails).await;

    let failed = staged.tick().await;
    staged.copy_answers(TWO_HOURS);
    let asked_again = staged.tick().await;

    assert_eq!(
        [
            CopyVerdict {
                grab: (GrabStatus::Grabbed, None),
                reason: None,
                holds: vec![QualityTier::WebDl720p],
            },
            CopyVerdict {
                grab: (GrabStatus::Imported, None),
                reason: None,
                holds: vec![QualityTier::WebDl1080p],
            },
        ],
        [failed, asked_again],
        "nothing is decided until the file answers",
    );
    staged.storage.close().await;
}

// A 700 MiB file holds two hours of 1080p but not of 2160p.
#[tokio::test]
async fn a_claimed_file_naming_no_tier_is_held_to_its_grab_title_s_runtime_floor() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    let placement = Placement::seed(
        &storage,
        &lib.path().to_string_lossy(),
        test_util::quality_profile(
            "4K",
            MediaType::Movies,
            &FOUR_K_ORDER,
            QualityTier::WebDl2160p,
        ),
    )
    .await;
    let movie_id = storage
        .movies()
        .create(&NewMovie {
            year: Some(2024),
            runtime_minutes: Some(120),
            digital_release_at: Some(at(1_000)),
            added_at: at(2_000),
            ..test_util::new_movie(603, "Test Movie", placement)
        })
        .await
        .expect("create movie")
        .id;
    let held = hold_file(&storage, lib.path(), movie_id, QualityTier::BluRay1080p).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-small".to_owned()),
            media_target: Some(movie_target(movie_id)),
            ..test_util::new_grab("rid-hash-small", UHD_COPY, 100)
        })
        .await
        .expect("grab");
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("a1b2c3d4");
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join("a1b2c3d4.mkv"));
    let client = FakeDownloadClient::new();
    client.add_completed("hash-small", "a1b2c3d4", release);

    super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
        .await
        .expect("import tick");

    assert_eq!(
        (
            (GrabStatus::Failed, Some(BlocklistKind::Permanent)),
            vec![QualityTier::BluRay1080p],
            true,
        ),
        (
            grab_verdict(&storage, "hash-small").await,
            held_tiers(&storage, movie_id).await,
            held.exists(),
        ),
        "a file too small for two hours of the 2160p its grab's title names is no copy of the \
             movie: its grab retires as unusable and the held Blu-ray stays",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untargeted_movie_download_holding_only_an_archive_is_left_alone() {
    let lib = TempDir::new().expect("library dir");
    let TestStorage { storage, dir: _db } = storage().await;
    seed_movie_rooted(&storage, &lib.path().to_string_lossy()).await;
    record_movie_grab(&storage, None, "hash-raw-rar").await;

    let _dl =
        tick_over_one_file(&storage, "hash-raw-rar", "test.movie.2024.1080p.web-dl.rar").await;

    assert_eq!(
        (GrabStatus::Grabbed, None),
        grab_verdict(&storage, "hash-raw-rar").await,
        "a download no movie grab is behind may belong to another loop, so the movie loop never retires it",
    );
    storage.close().await;
}

async fn tick_over_one_file(storage: &Storage, handle: &str, file_name: &str) -> TempDir {
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    std::fs::write(release.join(file_name), b"a few bytes").expect("download file");
    let client = FakeDownloadClient::new();
    client.add_completed(handle, "Test Movie", release);
    super::import_completed_with_client(&removal_collaborators(storage), 1, &client)
        .await
        .expect("import tick");
    dl
}

async fn grab_verdict(storage: &Storage, handle: &str) -> (GrabStatus, Option<BlocklistKind>) {
    let grab = storage
        .grab_history()
        .by_external_id(handle)
        .await
        .expect("grab lookup")
        .expect("grab row");
    let kind = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .find(|entry| entry.release_id == grab.release_id)
        .map(|entry| entry.kind);
    (grab.status, kind)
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

const NEEDS_A_USENET_CLIENT: &str = "no enabled download client can service this release: \
                                         an .nzb release needs an enabled SABnzbd or NZBGet \
                                         download client";

async fn seed_usenet_indexer(storage: &Storage, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "primary",
            TrackerKind::Newznab,
            &format!("{}/api", server.uri()),
            &[2040],
        ))
        .await
        .expect("indexer");
}

async fn unfetched_nzb_host() -> MockServer {
    use wiremock::{Mock, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<?xml version=\"1.0\"?><nzb></nzb>".as_slice(),
            "application/x-nzb",
        ))
        .expect(0)
        .mount(&server)
        .await;
    server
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

#[tokio::test]
async fn a_movie_grab_of_a_newznab_release_needs_a_usenet_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let indexer = unfetched_nzb_host().await;
    seed_usenet_indexer(&storage, &indexer).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);

    let err = manual_grab(
        &collaborators,
        movie_id,
        &format!("{}/getnzb/1.nzb?apikey=k", indexer.uri()),
    )
    .await
    .expect_err("no enabled client takes an NZB");

    assert!(
        matches!(&err, cider_import::ImportError::NoCapableClient { detail }
            if detail == NEEDS_A_USENET_CLIENT),
        "the grab names the clients an NZB needs, got {err:?}",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(
        history
            .iter()
            .all(|row| row.event != MovieHistoryKind::Grabbed),
        "nothing was recorded as grabbed",
    );
    storage.close().await;
}

// The REST movie grab names the indexer its release came from, so a Usenet
// release whose `.nzb` link sits on another host than its indexer is told
// from a torrent by that label: by host alone it would be fetched as a
// `.torrent` and pushed to qBittorrent.
#[tokio::test]
async fn a_rest_movie_grab_classifies_a_usenet_release_by_its_indexer_label() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let indexer = unfetched_nzb_host().await;
    seed_usenet_indexer(&storage, &indexer).await;
    let link_host = unfetched_nzb_host().await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
    let collaborators = quiet_collaborators(&storage);
    let body = serde_json::json!({
        "release_id": "rid-rest",
        "title": ROUTED_RELEASE_TITLE,
        "download_url": format!(
            "http://localhost:{}/getnzb/1.nzb?apikey=k",
            link_host.address().port()
        ),
        "indexer": "primary",
    });
    let request: cider_api::movie_routes::request::GrabReleaseRequest =
        serde_json::from_value(body).expect("the REST movie grab body carries the indexer");
    let release = SearchResult::from(request);

    let err = cider_api::MovieLibrary::grab(collaborators.as_ref(), movie_id, &release, at(10_000))
        .await
        .expect_err("no enabled client takes an NZB");

    assert!(
        matches!(&err, cider_import::ImportError::NoCapableClient { detail }
            if detail == NEEDS_A_USENET_CLIENT),
        "the grab is the 400 naming the clients an NZB needs, got {err:?}",
    );
    assert_eq!(
        0,
        qbit_adds(&qbit).await,
        "qBittorrent is never handed the NZB"
    );
    assert_eq!(Vec::<i64>::new(), recorded_clients(&storage).await);
    // `link_host`'s `expect(0)` verifies on drop: the link was never fetched.
    storage.close().await;
}

async fn production_shaped_grab<F>(download_url: F) -> Vec<i64>
where
    F: FnOnce(&MockServer) -> String,
{
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let qbit =
        cider_test_support::mocks::qbittorrent_mock("cider", ROUTED_RELEASE_TITLE, "/dl").await;
    assert_eq!(
        1,
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await,
        "qBittorrent is client 1",
    );
    assert_eq!(
        2,
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await,
        "Soulseek is client 2",
    );
    let tracker = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/movie.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"d8:announce4:test4:infod4:name5:Movieee".to_vec()),
        )
        .mount(&tracker)
        .await;
    let collaborators = quiet_collaborators(&storage);

    manual_grab(&collaborators, movie_id, &download_url(&tracker))
        .await
        .expect("the production-shaped grab succeeds");

    assert_eq!(1, qbit_adds(&qbit).await, "qBittorrent received the push");
    let recorded = recorded_clients(&storage).await;
    storage.close().await;
    recorded
}

// A download-client URL the fail-closed default egress policy refuses.
const BLOCKED_CLIENT_URL: &str = "http://192.168.1.10:8080";

fn fail_closed_collaborators(
    storage: &Storage,
    tmdb: Option<&MockServer>,
) -> Arc<MovieCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let mut config = TmdbConfig::new("test-key".to_owned()).expect("config");
    if let Some(tmdb) = tmdb {
        config = config.with_base_urls(
            BaseUrl::parse(&format!("{}/3/", tmdb.uri())).expect("tmdb base"),
            Url::parse(&format!("{}/images/", tmdb.uri())).expect("tmdb images"),
        );
    }
    let metadata = TmdbProvider::create(config).expect("provider");
    Arc::new(MovieCollaborators::from_parts(
        storage.clone(),
        metadata,
        Arc::new(bus),
        AdapterCache::default(),
    ))
}

#[tokio::test]
async fn a_movie_refresh_after_a_cached_read_fetches_tmdb_again() {
    use cider_api::MovieLibrary as _;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    let tmdb = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/3/movie/533535"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(cider_test_support::mocks::tmdb_movie_body()),
        )
        .expect(2)
        .mount(&tmdb)
        .await;
    let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));

    collaborators
        .refresh_movie(movie_id, at(9_000))
        .await
        .expect("the first refresh");
    collaborators
        .refresh_movie(movie_id, at(9_001))
        .await
        .expect("the second refresh");
    storage.close().await;
}

#[tokio::test]
async fn a_movie_grab_with_an_egress_blocked_client_is_egress_blocked_and_records_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = manual_grab(&collaborators, movie_id, ROUTED_MAGNET)
        .await
        .expect_err("the chosen client is egress-blocked");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the grab rejects with the egress guard's wording, got {err:?}",
    );
    assert_eq!(
        Vec::<i64>::new(),
        recorded_clients(&storage).await,
        "no grab row is recorded",
    );
    let history = storage
        .movie_history()
        .by_movie(movie_id)
        .await
        .expect("history");
    assert!(history.is_empty(), "nothing was recorded: {history:?}");
    storage.close().await;
}

// A manual movie search reads indexers only: an egress-blocked download
// client no longer turns it into a 400, nor any other non-grab verb.
#[tokio::test]
async fn manual_movie_search_builds_no_download_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let tmdb = cider_test_support::mocks::tmdb_mock().await;
    let collaborators = fail_closed_collaborators(&storage, Some(&tmdb));
    let movie = storage
        .movies()
        .by_id(movie_id)
        .await
        .expect("movie")
        .expect("the seeded movie")
        .movie;

    let searched = cider_api::MovieLibrary::search(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect("the manual search runs with an egress-blocked client");
    assert_eq!(
        ReleaseSearchView::default(),
        searched,
        "the search runs over the (empty) indexer set",
    );
    cider_api::MovieLibrary::list(collaborators.as_ref(), &MovieFilter::default())
        .await
        .expect("the list serves");
    cider_api::MovieLibrary::history(collaborators.as_ref(), movie_id)
        .await
        .expect("the history serves");
    cider_api::MovieLibrary::add(
        collaborators.as_ref(),
        &AddMovie {
            tmdb_id: TmdbId::try_from(cider_test_support::mocks::FIXTURE_TMDB_ID).expect("tmdb id"),
            root_folder_id: movie.root_folder_id,
            quality_profile_id: movie.quality_profile_id,
            monitored: true,
        },
        at(10_000),
    )
    .await
    .expect("the add serves");
    storage.close().await;
}

#[tokio::test]
async fn movie_search_missing_rejects_when_the_only_client_is_egress_blocked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect_err("nothing is left to route to");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the verb rejects with the egress guard's wording, got {err:?}",
    );
    storage.close().await;
}

// A permitted Soulseek client takes no movie release, so a blocked
// qBittorrent beside it leaves the verb nowhere to send one.
#[tokio::test]
async fn movie_search_missing_rejects_when_no_permitted_client_takes_a_movie_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Soulseek,
        "https://slskd.example",
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let err = cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
        .await
        .expect_err("no permitted client takes a movie release");

    assert!(
        matches!(&err, ImportError::EgressBlocked { detail }
            if detail.starts_with("download-client url")),
        "the verb rejects with the blocked qBittorrent's refusal, got {err:?}",
    );
    storage.close().await;
}

// The music leg's shape: a blocked row rejects the verb only when it leaves
// no client to route to.
#[tokio::test]
async fn movie_search_missing_runs_while_another_client_is_permitted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movie_id = seed_movie(&storage).await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        BLOCKED_CLIENT_URL,
    )
    .await;
    seed_client(
        &storage,
        DownloadClientKind::Qbittorrent,
        "https://qbit.example",
    )
    .await;
    let collaborators = fail_closed_collaborators(&storage, None);

    let summary =
        cider_api::MovieLibrary::search_missing(collaborators.as_ref(), movie_id, at(10_000))
            .await
            .expect("a permitted client is still routable")
            .expect("the movie exists");

    assert_eq!(
        SearchMissingSummary {
            considered: 1,
            rejected: 1,
            ..SearchMissingSummary::default()
        },
        summary,
        "the wanted movie was searched",
    );
    storage.close().await;
}

// Production runs qBittorrent id 1 beside Soulseek id 2, and every movie
// release is a magnet or a `.torrent`: routing must keep each grab on id 1.
#[tokio::test]
async fn a_qbittorrent_only_install_grabs_exactly_as_before() {
    assert_eq!(
        vec![1],
        production_shaped_grab(|_tracker| ROUTED_MAGNET.to_owned()).await,
        "a magnet grab records qBittorrent, client 1",
    );
    assert_eq!(
        vec![1],
        production_shaped_grab(|tracker| format!("{}/dl/movie.torrent", tracker.uri())).await,
        "a .torrent grab records qBittorrent, client 1",
    );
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

async fn stage_completed_movie() -> (
    cider_test_support::FakeDownloadClient,
    Storage,
    (TempDir, TempDir, TempDir),
) {
    let lib = TempDir::new().expect("library dir");
    let TestStorage {
        storage,
        dir: db_dir,
    } = storage().await;
    let root_path = lib.path().to_string_lossy().into_owned();
    let movie_id = seed_movie_rooted(&storage, &root_path).await;
    storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-movie".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Movie,
                id: movie_id,
            }),
            ..test_util::new_grab("rid-movie", "Test Movie 2024", 100)
        })
        .await
        .expect("grab");

    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join("Test.Movie.2024.1080p.WEB-DL");
    std::fs::create_dir_all(&release).expect("mkdir release");
    stage_feature_sized_media(&release.join("Test.Movie.2024.1080p.WEB-DL.mkv"));

    let client = cider_test_support::FakeDownloadClient::new();
    client.add_completed("hash-movie", "Test Movie", release);
    (client, storage, (lib, db_dir, dl))
}

mod already_held {
    use cider_core::GrabStatus;

    use super::{
        FakeDownloadClient, TmdbId, import_movie, record_movie_grab, removal_collaborators,
        removal_grab_status,
    };

    #[tokio::test]
    async fn a_movie_grab_over_the_file_the_library_holds_is_imported_and_leaves_its_client() {
        let (_first, storage, (_lib, _db, dl)) = import_movie().await;
        let movie_id = storage
            .movies()
            .by_tmdb_id(TmdbId::try_from(603_u32).expect("tmdb id"))
            .await
            .expect("read movie")
            .expect("movie row")
            .id;
        record_movie_grab(&storage, Some(movie_id), "hash-again").await;
        let client = FakeDownloadClient::new();
        client.add_completed(
            "hash-again",
            "Test Movie",
            dl.path().join("Test.Movie.2024.1080p.WEB-DL"),
        );

        super::super::import_completed_with_client(&removal_collaborators(&storage), 1, &client)
            .await
            .expect("second import tick");

        let removed: Vec<(String, bool)> = client
            .removed()
            .into_iter()
            .map(|(handle, delete_files)| (handle.external_id, delete_files))
            .collect();
        assert_eq!(
            (vec![("hash-again".to_owned(), true)], GrabStatus::Imported),
            (removed, removal_grab_status(&storage, "hash-again").await),
            "a typed grab whose file the library already holds byte for byte is \
                 finalized as the TV loop does: grab imported, download removed with its files",
        );
        storage.close().await;
    }
}
