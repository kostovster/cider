use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use tempfile::TempDir;
use tokio::sync::Notify;

use axum::http::StatusCode;
use cider_api::config_routes::library_scan::{ReviewDecisionLock, ReviewQuery, adopt_review_item};
use cider_api::folder::FolderJudge;
use cider_api::{
    AdoptionOutcome, Agreement, EventHub, FolderView, MatchWhy, ReviewCandidate, ScanLive,
    ScanReviewError, ScanReviewExecutor as _, UnrecordedFile, YearAgreement,
};
use cider_common::base_url::BaseUrl;
use cider_common::error::CiderError;
use cider_core::{
    Album, AlbumCredit, AlbumEdition, AlbumMetadata, AlbumMetadataSearchResult, Artist,
    ArtistMetadata, CandidateRef, CreditedArtist, EpisodeDetail, MbId, MediaType, PartialDate,
    ReleaseType, SeriesCandidate, SeriesDetail, SeriesStatus, TmdbId, Track, TrackMetadata, TvdbId,
};
use cider_events::{
    BusConfig, EventBus, LibraryChange, LibraryChangeAction, LibraryPublisher, NoopLibraryPublisher,
};
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_metadata::{MetadataError, MusicMetadataProviderCore, SeriesMetadataProviderCore};
use cider_storage::test_util::{TestStorage, storage};
use cider_storage::{
    NewRootFolder, NewScanReviewItem, NewTrack, ParsedGuess, ReviewMedia, ReviewStatus, ScanEnd,
    ScanReviewItem, Storage,
};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::fake_series_metadata::{FakeSeriesMetadataProvider, SeriesCall};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeFailure, FakeMusicMetadataProvider};
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::rejudge::Rejudged;
use super::{CiderScanPipeline, ScanCollaborators};
use crate::library_publisher::test::RecordingLibrary;
use crate::library_scan::walk::ScanUnit;
use crate::library_scan::{
    Deferral, LibraryScanEngine, RunEnd, ScanError, ScanPipeline, Unanswered, UnitVerdict,
};
use crate::movies::MovieCollaborators;
use crate::music::MusicCollaborators;
use crate::shared_parts::SharedParts;
use crate::stopping::StopSignal;
use crate::tv::TvCollaborators;

mod albums;
mod edition_choice;
mod edition_today;
mod editions;
mod fingerprints;
mod left_out;
mod library_copies;
mod movies;
mod partials;
mod placement;
mod proof;
mod provider_failures;
mod rejudge;
mod review_pass;
mod review_screen;
mod series;
mod shelf;
mod song_names;
mod tidy_up;
mod undone;

const ADOPTION_DEADLOCK_GUARD: Duration = Duration::from_secs(10);

const MUSICBRAINZ_USER_AGENT: &str =
    "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

const SHOW_TITLE: &str = "Show";
const SHOW_TVDB: i64 = 121_361;
const SHOW_TMDB: i64 = 1396;
const OTHER_SERIES_TVDB: i64 = 707_070;

fn scan_collaborators(
    movie: Option<Arc<MovieCollaborators>>,
    tv: Option<Arc<TvCollaborators>>,
    music: Option<Arc<MusicCollaborators>>,
) -> ScanCollaborators {
    ScanCollaborators {
        movie,
        tv,
        music,
        fingerprints: None,
    }
}

fn episode(season: u16, number: u16) -> EpisodeDetail {
    EpisodeDetail {
        season_number: season,
        episode_number: number,
        absolute_number: Some(number),
        title: Some(format!("S{season:02}E{number:02}")),
        aired_at: None,
        overview: None,
    }
}

fn confident(episodes: Vec<EpisodeDetail>) -> FakeSeriesMetadataProvider {
    let show = TvdbId::try_from(SHOW_TVDB).expect("tvdb");
    let other = TvdbId::try_from(OTHER_SERIES_TVDB).expect("tvdb");
    FakeSeriesMetadataProvider::new()
        .with_candidates(vec![tmdb_row(SHOW_TITLE, SHOW_TMDB)])
        .with_tvdb_id(TmdbId::try_from(SHOW_TMDB).expect("tmdb"), show)
        .with_series(show, show_detail(show))
        .with_episodes(show, episodes.clone())
        .with_series(other, show_detail(other))
        .with_episodes(other, episodes)
}

fn tmdb_row(title: &str, tmdb_id: i64) -> SeriesCandidate {
    SeriesCandidate {
        title: title.to_owned(),
        original_title: None,
        year: Some(2019),
        overview: None,
        tmdb_id: Some(TmdbId::try_from(tmdb_id).expect("tmdb")),
        imdb_id: None,
        poster_url: None,
    }
}

fn show_detail(tvdb_id: TvdbId) -> SeriesDetail {
    SeriesDetail {
        title: SHOW_TITLE.to_owned(),
        original_title: None,
        year: Some(2019),
        status: SeriesStatus::Continuing,
        overview: None,
        imdb_id: None,
        tmdb_id: None,
        tvdb_id: Some(tvdb_id),
        genres: Vec::new(),
        network: None,
        poster_url: None,
        backdrop_url: None,
        original_language: None,
        trailer_key: None,
        cast: Vec::new(),
        certification: None,
    }
}

async fn tv_harness(episodes: Vec<EpisodeDetail>) -> (CiderScanPipeline, Storage, TempDir) {
    tv_harness_over(Box::new(confident(episodes))).await
}

async fn tv_harness_over(
    provider: Box<dyn SeriesMetadataProviderCore>,
) -> (CiderScanPipeline, Storage, TempDir) {
    tv_harness_telling(provider, Arc::new(NoopLibraryPublisher)).await
}

async fn tv_harness_telling(
    provider: Box<dyn SeriesMetadataProviderCore>,
    library: Arc<dyn LibraryPublisher>,
) -> (CiderScanPipeline, Storage, TempDir) {
    scan_harness(Some(MediaType::Tv), library, |storage, events| {
        let bundle = Arc::new(TvCollaborators::from_parts(
            storage.clone(),
            Arc::from(provider),
            events.clone(),
            cider_search::AdapterCache::default(),
        ));
        scan_collaborators(None, Some(bundle), None)
    })
    .await
}

// The root folder of `root` lies at `<dir>/<its storage name>`: "movies",
// "tv" or "music".
async fn scan_harness(
    root: Option<MediaType>,
    library: Arc<dyn LibraryPublisher>,
    wire: impl FnOnce(&Storage, &Arc<EventBus>) -> ScanCollaborators,
) -> (CiderScanPipeline, Storage, TempDir) {
    let TestStorage { storage, dir } = storage().await;
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let events = Arc::new(bus);
    if let Some(media) = root {
        let root = dir.path().join(media.as_str());
        fs::create_dir_all(&root).expect("mkdir root");
        add_root(&storage, &root, media).await;
    }
    let collaborators = wire(&storage, &events);
    let pipeline = CiderScanPipeline::new(
        &SharedParts::for_tests(storage.clone(), events),
        library,
        collaborators,
        ReviewDecisionLock::default(),
    );
    (pipeline, storage, dir)
}

async fn bare_pipeline() -> (CiderScanPipeline, Storage, TempDir) {
    scan_harness(None, Arc::new(NoopLibraryPublisher), |_, _| {
        scan_collaborators(None, None, None)
    })
    .await
}

async fn add_root(storage: &Storage, path: &Path, media_type: MediaType) -> i64 {
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: path.to_string_lossy().into_owned(),
            media_type,
            created_at: Timestamp::now(),
        })
        .await
        .expect("root folder")
        .id
}

fn utf8(path: &Path) -> String {
    path.to_str().expect("a staged path is UTF-8").to_owned()
}

fn stage_show_unit(dir: &TempDir) -> ScanUnit {
    stage_show_episodes(dir, &[(1, 1)])
}

fn stage_show_episodes(dir: &TempDir, episodes: &[(u16, u16)]) -> ScanUnit {
    let series_dir = dir.path().join("tv").join("Show (2019)");
    let files = episodes
        .iter()
        .map(|&(season, number)| {
            let season_dir = series_dir.join(format!("Season {season:02}"));
            fs::create_dir_all(&season_dir).expect("mkdir season");
            let mkv = season_dir.join(format!("S{season:02}E{number:02} - Title.mkv"));
            fs::write(&mkv, b"x").expect("write episode file");
            utf8(&mkv)
        })
        .collect();
    ScanUnit {
        media_type: MediaType::Tv,
        key: utf8(&series_dir),
        files,
    }
}

async fn monitored_flags(storage: &Storage, series_id: i64) -> BTreeMap<String, bool> {
    let seasons = storage
        .seasons()
        .by_series(series_id)
        .await
        .expect("seasons");
    let numbers: BTreeMap<i64, u16> = seasons
        .iter()
        .map(|season| (season.id, season.number))
        .collect();
    let episodes = storage
        .episodes()
        .by_series(series_id)
        .await
        .expect("episodes");
    let episode_flags = episodes.iter().map(|episode| {
        let (season, number) = (numbers[&episode.season_id], episode.number);
        (format!("S{season:02}E{number:02}"), episode.monitored)
    });
    seasons
        .iter()
        .map(|season| (format!("S{:02}", season.number), season.monitored))
        .chain(episode_flags)
        .collect()
}

fn flag_map(flags: &[(&str, bool)]) -> BTreeMap<String, bool> {
    flags
        .iter()
        .map(|&(key, monitored)| (key.to_owned(), monitored))
        .collect()
}

async fn series_review_row(storage: &Storage, unit: &ScanUnit, tvdb_ids: &[i64]) -> ScanReviewItem {
    let ids: Vec<String> = tvdb_ids.iter().map(|id| format!("tvdb:{id}")).collect();
    review_row(
        storage,
        ReviewMedia::Series,
        &unit.key,
        stored_listing(&ids),
        1_000,
    )
    .await
}

async fn review_row(
    storage: &Storage,
    media_type: ReviewMedia,
    path: impl Into<String>,
    candidates: String,
    created_at: i64,
) -> ScanReviewItem {
    storage
        .scan_review_items()
        .upsert(&NewScanReviewItem {
            media_type,
            path: path.into(),
            parsed_guess: None,
            candidates,
            created_at,
        })
        .await
        .expect("enqueue review item")
}

// The operator's Adopt of `release_group` (by `ARTIST_MB`) on a row for
// `unit` listing it alone, as an earlier scan left it.
async fn adopt_listed(
    pipeline: &CiderScanPipeline,
    storage: &Storage,
    unit: &ScanUnit,
    release_group: &str,
) -> Result<AdoptionOutcome, ScanReviewError> {
    let candidate = music_candidate(release_group);
    let item = review_row(
        storage,
        ReviewMedia::Music,
        &unit.key,
        stored_listing(&[&candidate]),
        1_000,
    )
    .await;
    pipeline
        .adopt(&item, &candidate_ref(&candidate), Timestamp::now())
        .await
}

#[derive(Debug, PartialEq)]
struct ReviewAnswer {
    status: axum::http::StatusCode,
    envelope: serde_json::Value,
}

async fn review_error_response(err: cider_api::ScanReviewError) -> ReviewAnswer {
    use axum::response::IntoResponse as _;

    let response = cider_common::error::CiderError::from(err).into_response();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    ReviewAnswer {
        status,
        envelope: serde_json::from_slice(&bytes).expect("an error envelope"),
    }
}

fn unprocessable(message: &str) -> ReviewAnswer {
    ReviewAnswer {
        status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        envelope: serde_json::json!({ "code": "unprocessable", "message": message }),
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Refusal {
    status: StatusCode,
    message: String,
    files: Vec<UnrecordedFile>,
}

pub(super) fn refusal_of(err: ScanReviewError) -> Refusal {
    let files = match &err {
        ScanReviewError::NoFileMatched { files, .. } => files.clone(),
        _ => Vec::new(),
    };
    let answer = CiderError::from(err);
    Refusal {
        status: answer.status(),
        message: answer.public_message(),
        files,
    }
}

pub(super) fn refused(status: StatusCode, message: &str) -> Refusal {
    Refusal {
        status,
        message: message.to_owned(),
        files: Vec::new(),
    }
}

#[derive(Debug, PartialEq)]
struct RefusedAdopt {
    status: StatusCode,
    log: String,
    kept_message: String,
    retryable: bool,
    adds_a_title: bool,
}

impl RefusedAdopt {
    fn unread(path: &Path, cause: &str) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            log: format!(
                "internal: review folder read failed: file operation failed on {}: {cause}",
                path.display(),
            ),
            kept_message: "internal server error".to_owned(),
            retryable: true,
            adds_a_title: false,
        }
    }
}

async fn refused_adopt(
    pipeline: CiderScanPipeline,
    storage: &Storage,
    media: MediaType,
    key: &Path,
    candidate: &str,
) -> RefusedAdopt {
    let unit = ScanUnit {
        media_type: media,
        key: utf8(key),
        files: Vec::new(),
    };
    let row = review_row(
        storage,
        media.into(),
        &unit.key,
        stored_listing(&[candidate]),
        1_000,
    )
    .await;
    let decisions = pipeline.decisions.clone();

    let refused = adopt_review_item(
        storage.clone(),
        Arc::new(pipeline),
        decisions,
        row.id,
        candidate_ref(candidate),
    )
    .await
    .expect_err("the adopt is refused");

    let kept = storage
        .scan_review_items()
        .get(row.id)
        .await
        .expect("get")
        .expect("the row")
        .last_refusal
        .expect("the row keeps the refusal");
    let movie = storage
        .movies()
        .by_tmdb_id(TmdbId::try_from(MOVIE_TMDB).expect("tmdb"))
        .await
        .expect("by_tmdb_id");
    let series = storage
        .series()
        .by_tvdb_id(TvdbId::try_from(SHOW_TVDB).expect("tvdb"))
        .await
        .expect("by_tvdb_id");
    let artists = storage.artists().list().await.expect("artists");
    RefusedAdopt {
        status: refused.status(),
        log: refused.to_string(),
        kept_message: kept.message,
        retryable: kept.retryable,
        adds_a_title: movie.is_some() || series.is_some() || !artists.is_empty(),
    }
}

async fn records_episode_file(storage: &Storage, file: &Path) -> bool {
    storage
        .episode_files()
        .by_path(file.to_str().expect("utf8 path"))
        .await
        .expect("by_path")
        .is_some()
}

const MOVIE_TMDB: u32 = 550;

fn movie_search_body() -> serde_json::Value {
    serde_json::json!({
        "page": 1,
        "results": [{
            "id": MOVIE_TMDB,
            "title": "Film",
            "release_date": "2020-10-15",
            "overview": "",
            "poster_path": null
        }]
    })
}

fn movie_detail_body() -> serde_json::Value {
    serde_json::json!({
        "id": MOVIE_TMDB,
        "title": "Film",
        "original_title": "Film",
        "release_date": "2020-10-15",
        "runtime": 100,
        "imdb_id": "tt0137523",
        "overview": "",
        "original_language": "en",
        "genres": [],
        "poster_path": null,
        "backdrop_path": null,
        "videos": { "results": [] },
        "credits": { "cast": [] },
        "release_dates": {
            "results": [{
                "iso_3166_1": "US",
                "release_dates": [
                    { "type": 3, "release_date": "2020-10-15T00:00:00.000Z", "certification": "PG" }
                ]
            }]
        }
    })
}

// A leg whose provider is unwired
// used to enqueue a no-match review row, which the resume guard treats as
// terminal, so the unit was stranded even after the operator
// supplied the key. It must defer instead, leaving NO row behind.
#[tokio::test]
async fn an_unwired_leg_defers_its_unit_and_writes_no_review_row() {
    let (pipeline, storage, dir) = bare_pipeline().await;

    for (media, dir_name, file_name, setting) in [
        (
            MediaType::Movies,
            "movies",
            "Film (2020) Bluray-1080p.mkv",
            "TMDB API key",
        ),
        (MediaType::Tv, "tv", "S01E01 - Pilot.mkv", "TMDB API key"),
        (
            MediaType::Music,
            "music",
            "01 - Track.flac",
            "MusicBrainz contact email",
        ),
    ] {
        let media_dir = dir.path().join(dir_name);
        fs::create_dir_all(&media_dir).expect("mkdir");
        let file = media_dir.join(file_name);
        fs::write(&file, b"x").expect("write");
        let unit = ScanUnit {
            media_type: media,
            key: utf8(&file),
            files: vec![utf8(&file)],
        };

        let verdict = pipeline
            .process(&unit, 1_000)
            .await
            .expect("an unconfigured provider is not a run failure");
        assert!(
            matches!(
                &verdict,
                UnitVerdict::Deferred(Deferral::Unconfigured(reason)) if reason.contains(setting)
            ),
            "{media:?} with no provider defers rather than deciding, naming the \
                 {setting} setting as Settings labels it, got {verdict:?}",
        );
    }
    assert_eq!(
        0,
        storage
            .scan_review_items()
            .count_pending()
            .await
            .expect("review count"),
        "not one unit was written to the review queue, so all three stay re-classifiable",
    );
    storage.close().await;
}

async fn movie_harness(server: &MockServer) -> (CiderScanPipeline, Storage, TempDir) {
    movie_harness_telling(server, Arc::new(NoopLibraryPublisher)).await
}

async fn movie_harness_telling(
    server: &MockServer,
    library: Arc<dyn LibraryPublisher>,
) -> (CiderScanPipeline, Storage, TempDir) {
    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_search_body()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/3/movie/{MOVIE_TMDB}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(movie_detail_body()))
        .mount(server)
        .await;

    scan_harness(Some(MediaType::Movies), library, |storage, events| {
        let base = BaseUrl::parse(&format!("{}/3/", server.uri())).expect("base url");
        let image = Url::parse("https://img.test/").expect("image url");
        let config = TmdbConfig::new("test-key".to_owned())
            .expect("config")
            .with_base_urls(base, image)
            .with_region("US".to_owned());
        let provider = TmdbProvider::create(config).expect("provider builds");
        let bundle = Arc::new(MovieCollaborators::from_parts(
            storage.clone(),
            provider,
            events.clone(),
            cider_search::AdapterCache::default(),
        ));
        scan_collaborators(Some(bundle), None, None)
    })
    .await
}

fn stage_movie_unit(dir: &TempDir) -> ScanUnit {
    let movie_dir = dir.path().join("movies").join("Film (2020)");
    fs::create_dir_all(&movie_dir).expect("mkdir movie");
    let mkv = movie_dir.join("Film (2020) Bluray-1080p.mkv");
    fs::write(&mkv, b"x").expect("write movie file");
    ScanUnit {
        media_type: MediaType::Movies,
        key: utf8(&mkv),
        files: vec![utf8(&mkv)],
    }
}

const ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const RELEASE_GROUP_MB: &str = "b1392450-e666-3926-a536-22c65f834433";
const MUSIC_ARTIST: &str = "Artist";
const MUSIC_ALBUM: &str = "Album";
const OTHER_RELEASE_GROUP_MB: &str = "c2c3e0a4-5f1d-4c2b-9d6e-7f8a9b0c1d2e";
// Shares no letter with `MUSIC_ALBUM`, so each album's unit scores the other
// album at zero and resolves to its own.
const OTHER_MUSIC_ALBUM: &str = "Zenith";
const GAP_RELEASE_GROUP_MB: &str = "d1e2f3a4-b5c6-4d7e-8f90-a1b2c3d4e5f6";
// Shares no letter with `MUSIC_ALBUM` or `OTHER_MUSIC_ALBUM`; the artist's
// discography does not list it.
const GAP_MUSIC_ALBUM: &str = "Gypsy";
const VANISHED_RELEASE_GROUP_MB: &str = "e5f6a7b8-c9d0-4e1f-a2b3-c4d5e6f7a8b9";
// Shares no letter with the other albums; the search lists it, the lookup by
// id no longer knows it.
const VANISHED_MUSIC_ALBUM: &str = "Frock";
// A release group MusicBrainz merged into `RELEASE_GROUP_MB`: its lookup
// answers with the surviving group.
const MERGED_RELEASE_GROUP_MB: &str = "f0e1d2c3-b4a5-4968-8776-a5b4c3d2e1f0";

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("mbid parses")
}

fn cover_art(release_group: &str) -> String {
    format!("https://coverartarchive.org/release-group/{release_group}/front-500")
}

fn music_records(tracklists: bool) -> FakeMusicMetadataProvider {
    let track = TrackMetadata {
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: "Track".to_owned(),
        artist_credit: MUSIC_ARTIST.to_owned(),
        duration_ms: None,
    };
    let records = FakeMusicMetadataProvider::new()
        .with_artist(music_artist())
        .with_release_group_hits(vec![
            release_group_hit(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
            release_group_hit(OTHER_RELEASE_GROUP_MB, OTHER_MUSIC_ALBUM, 2021),
            release_group_hit(GAP_RELEASE_GROUP_MB, GAP_MUSIC_ALBUM, 2019),
            release_group_hit(VANISHED_RELEASE_GROUP_MB, VANISHED_MUSIC_ALBUM, 2018),
        ])
        .with_release_groups(
            &mbid(ARTIST_MB),
            vec![
                album_record(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
                album_record(OTHER_RELEASE_GROUP_MB, OTHER_MUSIC_ALBUM, 2021),
                album_record(GAP_RELEASE_GROUP_MB, GAP_MUSIC_ALBUM, 2019),
            ],
        )
        .with_release_group(
            &mbid(MERGED_RELEASE_GROUP_MB),
            album_record(RELEASE_GROUP_MB, MUSIC_ALBUM, 2020),
        );
    if tracklists {
        [
            RELEASE_GROUP_MB,
            OTHER_RELEASE_GROUP_MB,
            GAP_RELEASE_GROUP_MB,
            VANISHED_RELEASE_GROUP_MB,
            MERGED_RELEASE_GROUP_MB,
        ]
        .into_iter()
        .fold(records, |records, id| {
            records.with_tracks(&mbid(id), vec![track.clone()])
        })
    } else {
        records
    }
}

fn music_artist() -> ArtistMetadata {
    ArtistMetadata {
        mb_id: mbid(ARTIST_MB),
        name: MUSIC_ARTIST.to_owned(),
        sort_name: None,
        disambiguation: None,
        country: None,
        genres: Vec::new(),
        wikidata_qid: None,
    }
}

fn assert_never_searched_or_browsed(call: MusicCall) {
    assert!(
        !matches!(
            call,
            MusicCall::SearchArtist | MusicCall::ArtistReleaseGroups
        ),
        "the confident music scan path never searches an artist or browses a discography, got {call:?}",
    );
}

fn fake_music() -> FakeMusicMetadataProvider {
    music_records(true).before_each_call(Arc::new(|call| {
        Box::pin(async move { assert_never_searched_or_browsed(call) })
    }))
}

fn album_record(mb_id: &str, title: &str, year: u16) -> AlbumMetadata {
    AlbumMetadata {
        mb_id: mbid(mb_id),
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        first_release: PartialDate::parse(&year.to_string()),
        genres: Vec::new(),
    }
}

fn release_group_hit(mb_id: &str, title: &str, year: u16) -> AlbumMetadataSearchResult {
    AlbumMetadataSearchResult {
        mb_id: mbid(mb_id),
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        year: Some(year),
        credit: AlbumCredit::new(
            MUSIC_ARTIST.to_owned(),
            vec![CreditedArtist {
                mb_id: mbid(ARTIST_MB),
                name: MUSIC_ARTIST.to_owned(),
            }],
        ),
    }
}

fn write_flac_track(path: &Path, album: &str, release_group: &str) {
    write_flac_numbered(path, 1, "Track", album, release_group);
}

fn write_flac_numbered(path: &Path, number: u32, title: &str, album: &str, release_group: &str) {
    media_files::write_tagged_flac(path, None, &music_tags(number, title, album, release_group));
}

fn write_flac_lasting(path: &Path, duration_ms: u64, number: u32, title: &str) {
    media_files::write_tagged_flac(
        path,
        Some(Duration::from_millis(duration_ms)),
        &music_tags(number, title, MUSIC_ALBUM, RELEASE_GROUP_MB),
    );
}

fn music_tags<'tags>(
    number: u32,
    title: &'tags str,
    album: &'tags str,
    release_group: &'tags str,
) -> AudioTags<'tags> {
    AudioTags {
        track: Some(number),
        title: Some(title),
        artist: Some(MUSIC_ARTIST),
        album: Some(album),
        album_artist: Some(MUSIC_ARTIST),
        release_group: Some(release_group),
        ..AudioTags::default()
    }
}

fn stage_album_unit(dir: &TempDir, album: &str, year: u16, release_group: &str) -> ScanUnit {
    stage_unit_tagged_for(dir, album, year, album, release_group)
}

fn stage_unit_tagged_for(
    dir: &TempDir,
    folder_album: &str,
    year: u16,
    tag_album: &str,
    release_group: &str,
) -> ScanUnit {
    let album_dir = dir
        .path()
        .join("music")
        .join(MUSIC_ARTIST)
        .join(format!("{folder_album} ({year})"));
    fs::create_dir_all(&album_dir).expect("mkdir album");
    let flac = album_dir.join("01 - Track.flac");
    write_flac_track(&flac, tag_album, release_group);
    ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&album_dir),
        files: vec![utf8(&flac)],
    }
}

async fn monitored_albums(storage: &Storage, artist_id: i64) -> BTreeMap<String, bool> {
    storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .map(|album| (album.title, album.monitored))
        .collect()
}

async fn music_harness() -> (CiderScanPipeline, Storage, TempDir) {
    music_harness_with(Box::new(fake_music())).await
}

async fn music_harness_with(
    provider: Box<dyn MusicMetadataProviderCore>,
) -> (CiderScanPipeline, Storage, TempDir) {
    music_harness_telling(provider, Arc::new(NoopLibraryPublisher)).await
}

async fn music_harness_telling(
    provider: Box<dyn MusicMetadataProviderCore>,
    library: Arc<dyn LibraryPublisher>,
) -> (CiderScanPipeline, Storage, TempDir) {
    scan_harness(Some(MediaType::Music), library, |storage, events| {
        let shared = SharedParts::for_tests(storage.clone(), events.clone());
        let bundle = Arc::new(MusicCollaborators::new(&shared, provider));
        scan_collaborators(None, None, Some(bundle))
    })
    .await
}

fn stage_gap_unit_holding_another_albums_file(dir: &TempDir) -> ScanUnit {
    let unit = stage_unit_tagged_for(
        dir,
        GAP_MUSIC_ALBUM,
        2019,
        OTHER_MUSIC_ALBUM,
        OTHER_RELEASE_GROUP_MB,
    );
    // A title no album's tracklist lists, so the file lands on no track; its album tag
    // names another album and no release group holds the confident pick back.
    write_flac_by(
        Path::new(&unit.files[0]),
        "Elsewhere",
        MUSIC_ARTIST,
        OTHER_MUSIC_ALBUM,
    );
    unit
}

fn added(media: MediaType, id: i64) -> LibraryChange {
    LibraryChange::new(media, LibraryChangeAction::Added, id)
}

const FIRST_RELEASE_GROUP_MB: &str = "f1a2b3c4-d5e6-4f70-8192-a3b4c5d6e7f8";
const SECOND_RELEASE_GROUP_MB: &str = "f2a3b4c5-d6e7-4081-92a3-b4c5d6e7f809";

struct Listed {
    album: &'static str,
    track: &'static str,
}

fn listing(title: &str) -> Vec<TrackMetadata> {
    vec![TrackMetadata {
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: title.to_owned(),
        artist_credit: MUSIC_ARTIST.to_owned(),
        duration_ms: None,
    }]
}

fn two_release_groups(first: &Listed, second: &Listed) -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new()
        .with_artist(music_artist())
        .with_release_group_hits(vec![
            release_group_hit(FIRST_RELEASE_GROUP_MB, first.album, 2020),
            release_group_hit(SECOND_RELEASE_GROUP_MB, second.album, 2020),
        ])
        .with_release_groups(
            &mbid(ARTIST_MB),
            vec![
                album_record(FIRST_RELEASE_GROUP_MB, first.album, 2020),
                album_record(SECOND_RELEASE_GROUP_MB, second.album, 2020),
            ],
        )
        .with_tracks(&mbid(FIRST_RELEASE_GROUP_MB), listing(first.track))
        .with_tracks(&mbid(SECOND_RELEASE_GROUP_MB), listing(second.track))
}

// MusicBrainz often lists one album twice under one title, so neither is a
// confident match.
fn twin_release_groups(
    first_track: &'static str,
    second_track: &'static str,
) -> FakeMusicMetadataProvider {
    two_release_groups(
        &Listed {
            album: MUSIC_ALBUM,
            track: first_track,
        },
        &Listed {
            album: MUSIC_ALBUM,
            track: second_track,
        },
    )
}

fn stage_unit_titled(dir: &TempDir, title: &str) -> ScanUnit {
    stage_folder_titled(dir, &format!("{MUSIC_ALBUM} (2020)"), title)
}

// A file carrying no release-group tag, so neither candidate is the tagged one.
fn stage_folder_titled(dir: &TempDir, folder: &str, title: &str) -> ScanUnit {
    let album_dir = dir.path().join("music").join(MUSIC_ARTIST).join(folder);
    fs::create_dir_all(&album_dir).expect("mkdir album");
    let flac = album_dir.join(format!("01 - {title}.flac"));
    media_files::write_tagged_flac(
        &flac,
        None,
        &AudioTags {
            track: Some(1),
            title: Some(title),
            artist: Some(MUSIC_ARTIST),
            album: Some(MUSIC_ALBUM),
            ..AudioTags::default()
        },
    );
    ScanUnit {
        media_type: MediaType::Music,
        key: utf8(&album_dir),
        files: vec![utf8(&flac)],
    }
}

async fn files_per_release_group(storage: &Storage) -> [Option<usize>; 2] {
    let mut counted = [None, None];
    for (slot, release_group) in counted
        .iter_mut()
        .zip([FIRST_RELEASE_GROUP_MB, SECOND_RELEASE_GROUP_MB])
    {
        if let Some(album) = storage
            .albums()
            .by_mb_id(&mbid(release_group))
            .await
            .expect("by_mb_id")
        {
            let mut files = 0;
            for track in storage.tracks().by_album(album.id).await.expect("tracks") {
                files += storage
                    .track_files()
                    .by_track(track.id)
                    .await
                    .expect("files")
                    .len();
            }
            *slot = Some(files);
        }
    }
    counted
}

async fn review_candidate_ids(storage: &Storage, unit: &ScanUnit) -> Option<Vec<String>> {
    let row = storage
        .scan_review_items()
        .by_path(&unit.key)
        .await
        .expect("by_path")?;
    let candidates: Vec<serde_json::Value> =
        serde_json::from_str(&row.candidates).expect("candidates json");
    Some(
        candidates
            .iter()
            .map(|candidate| candidate["id"].as_str().expect("an id").to_owned())
            .collect(),
    )
}

fn music_candidate(release_group: &str) -> String {
    format!("mbid:{ARTIST_MB}:{release_group}")
}

// A pending row listing the two release groups, as an earlier scan left it.
async fn twin_review_row(storage: &Storage, unit: &ScanUnit) -> i64 {
    let candidates: Vec<serde_json::Value> = [FIRST_RELEASE_GROUP_MB, SECOND_RELEASE_GROUP_MB]
        .into_iter()
        .map(|release_group| {
            serde_json::json!({
                "id": music_candidate(release_group),
                "title": MUSIC_ALBUM,
                "artist": MUSIC_ARTIST,
                "score": 1.0,
            })
        })
        .collect();
    review_row(
        storage,
        ReviewMedia::Music,
        &unit.key,
        serde_json::Value::from(candidates).to_string(),
        1_000,
    )
    .await
    .id
}

async fn rejudge(pipeline: CiderScanPipeline) -> Rejudged {
    Arc::new(pipeline)
        .rejudge_pending_reviews()
        .await
        .expect("the pass runs")
}

// The pending music rows a pass starting now would judge.
async fn due_rows(storage: &Storage) -> Vec<i64> {
    storage
        .scan_review_items()
        .due_pending(
            ReviewMedia::Music,
            (Timestamp::now() - super::rejudge::REJUDGE_AFTER).as_second(),
        )
        .await
        .expect("the due rows")
}

async fn review_state_of(storage: &Storage, id: i64) -> ReviewStatus {
    storage
        .scan_review_items()
        .get(id)
        .await
        .expect("get")
        .expect("the row")
        .state
}

async fn store_first_release_group(storage: &Storage, title: &str) -> Track {
    use cider_storage::NewTrack;

    let album =
        seed_artist_with_album(storage, ARTIST_MB, FIRST_RELEASE_GROUP_MB, MUSIC_ALBUM).await;
    storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: title.to_owned(),
            duration_ms: None,
        })
        .await
        .expect("store the track")
}

async fn record_on(storage: &Storage, track: &Track, path: &Path) {
    use cider_storage::NewTrackFile;

    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track.id,
            path: path.to_string_lossy().into_owned(),
            size_bytes: 1,
            quality: None,
            parsed: None,
            imported_at: Timestamp::now(),
            grab_id: None,
        })
        .await
        .expect("the track holds a file");
}

fn music_folder(dir: &TempDir, folder: &str) -> PathBuf {
    dir.path().join("music").join(MUSIC_ARTIST).join(folder)
}

async fn row_at(storage: &Storage, media: MediaType, key: PathBuf) -> i64 {
    let unit = ScanUnit {
        media_type: media,
        key: utf8(&key),
        files: Vec::new(),
    };
    pending_row(storage, &unit, media.into(), None).await.id
}

async fn seed_artist(storage: &Storage, artist_mb: &str, name: &str) -> Artist {
    use cider_storage::NewArtist;

    let quality_profile_id = storage
        .quality_profiles()
        .list()
        .await
        .expect("quality profiles")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("the seeded music quality profile")
        .id;
    let metadata_profile_id = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("the seeded metadata profile")
        .id;
    let root_folder_id = storage
        .root_folders()
        .list()
        .await
        .expect("root folders")
        .first()
        .expect("the music root folder")
        .id;
    storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(artist_mb)),
            name: name.to_owned(),
            sort_name: name.to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id,
            quality_profile_id,
            root_folder_id,
            path: None,
            added_at: Timestamp::now(),
        })
        .await
        .expect("store the artist")
}

async fn seed_artist_with_album(
    storage: &Storage,
    artist_mb: &str,
    release_group: &str,
    title: &str,
) -> Album {
    let artist = seed_artist(storage, artist_mb, MUSIC_ARTIST).await;
    seed_album(storage, artist.id, release_group, title).await
}

async fn seed_album(storage: &Storage, artist_id: i64, release_group: &str, title: &str) -> Album {
    use cider_storage::NewAlbum;

    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(mbid(release_group)),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("store the album")
}

async fn seed_album_with_tracks(storage: &Storage, titles: &[&str]) -> Album {
    use cider_storage::NewTrack;

    let album = seed_artist_with_album(storage, ARTIST_MB, RELEASE_GROUP_MB, MUSIC_ALBUM).await;
    for (track_number, title) in (1_u16..).zip(titles) {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number,
                title: (*title).to_owned(),
                duration_ms: None,
            })
            .await
            .expect("store the track");
    }
    album
}

async fn records_every_file(storage: &Storage, unit: &ScanUnit) -> bool {
    let mut recorded = true;
    for file in &unit.files {
        recorded &= storage
            .track_files()
            .by_path(file)
            .await
            .expect("by_path")
            .is_some();
    }
    recorded
}

// With Plex and Jellyfin both live and all three legs wired, the scan's
// post-run refresh asks each server once per media type: one Plex section
// per leg and one Jellyfin library per leg, never a leg twice.
#[tokio::test]
async fn a_scan_refreshes_plex_and_jellyfin_once_per_wired_media_type() {
    let plex = cider_test_support::mocks::plex_mock().await;
    let jellyfin = cider_test_support::mocks::jellyfin_mock().await;
    let TestStorage { storage, dir: _dir } = storage().await;
    let (bus, _dispatcher) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    let mut config = boot_config(&plex);
    config.jellyfin = crate::config::JellyfinBlock {
        url: Some(jellyfin.uri()),
        api_key: Some(cider_common::config::SecretString::new(
            cider_test_support::mocks::JELLYFIN_API_KEY.to_owned(),
        )),
    };
    let egress = cider_common::settings_validation::EgressPolicy::new(true);
    let live_plex = crate::adapters::build_plex(&config.plex, egress.clone())
        .expect("the boot Plex block builds")
        .map(Arc::new);
    let live_jellyfin = crate::adapters::build_jellyfin(&config.jellyfin, egress)
        .expect("the boot Jellyfin block builds")
        .map(Arc::new);
    let mut shared = SharedParts {
        plex: live_plex,
        jellyfin: live_jellyfin,
        ..SharedParts::for_tests(storage.clone(), Arc::new(bus))
    };
    let movie = Some(Arc::new(MovieCollaborators::build(
        &shared,
        crate::adapters::build_tmdb(&config.metadata.tmdb)
            .expect("the TMDB block builds")
            .map(Arc::new)
            .expect("a TMDB key builds the provider"),
    )));
    let tv = Some(Arc::new(TvCollaborators::build(
        &shared,
        crate::adapters::build_tmdb(&config.metadata.tmdb)
            .expect("the TMDB block builds")
            .map(|tmdb| -> Arc<dyn cider_metadata::SeriesMetadataProviderCore> { Arc::new(tmdb) })
            .expect("a TMDB key builds the provider"),
    )));
    let music = crate::music::build_collaborators(&shared, &config)
        .expect("build the music bundle")
        .map(Arc::new);

    shared.stop = given_stop();
    let stopped = CiderScanPipeline::new(
        &shared,
        Arc::new(NoopLibraryPublisher),
        scan_collaborators(movie.clone(), tv.clone(), music.clone()),
        ReviewDecisionLock::default(),
    )
    .finalize(&ScanLive::default())
    .await
    .expect("a stopped scan reads nothing that can fail");
    let asked_while_stopping = cider_test_support::mocks::plex_refreshed_section_paths(&plex)
        .await
        .len();
    shared.stop = StopSignal::default();
    let ended = CiderScanPipeline::new(
        &shared,
        Arc::new(NoopLibraryPublisher),
        scan_collaborators(movie, tv, music),
        ReviewDecisionLock::default(),
    )
    .finalize(&ScanLive::default())
    .await
    .expect("the switch reads");

    assert_eq!(
        (RunEnd::Stopped, 0, RunEnd::Finished),
        (stopped, asked_while_stopping, ended),
        "a scan cider stops asks no server and is not over; the next start asks them",
    );

    let mut plex_paths = cider_test_support::mocks::plex_refreshed_section_paths(&plex).await;
    plex_paths.sort();
    assert_eq!(
        vec![
            "/library/sections/1/refresh".to_owned(),
            "/library/sections/2/refresh".to_owned(),
            "/library/sections/3/refresh".to_owned(),
        ],
        plex_paths,
        "Plex refreshes each wired leg's section once",
    );
    let mut jellyfin_paths =
        cider_test_support::mocks::jellyfin_refreshed_item_paths(&jellyfin).await;
    jellyfin_paths.sort();
    let mut expected: Vec<String> = [
        cider_test_support::mocks::JELLYFIN_MOVIES_ITEM_ID,
        cider_test_support::mocks::JELLYFIN_TV_ITEM_ID,
        cider_test_support::mocks::JELLYFIN_MUSIC_ITEM_ID,
    ]
    .iter()
    .map(|item_id| format!("/Items/{item_id}/Refresh"))
    .collect();
    expected.sort();
    assert_eq!(
        expected, jellyfin_paths,
        "Jellyfin refreshes each wired leg's library once",
    );
    storage.close().await;
}

fn given_stop() -> StopSignal {
    let stop = StopSignal::default();
    stop.give();
    stop
}

// A TMDB key and a MusicBrainz User-Agent, so every leg's bundle builds
// (neither provider is called by a refresh), plus a Plex block pointing at
// `server` with sections 1, 2 and 3 for movies, series and music.
fn boot_config(server: &MockServer) -> crate::config::CiderdConfig {
    let mut config = crate::config::CiderdConfig::default();
    config.metadata.tmdb.api_key = Some(cider_common::config::SecretString::new(
        "test-key".to_owned(),
    ));
    config.metadata.music.user_agent = Some("cider/0.1.0 (you@example.com)".to_owned());
    config.plex = crate::config::PlexBlock {
        url: Some(server.uri()),
        token: Some(cider_common::config::SecretString::new(
            "boot-token".to_owned(),
        )),
        movies_section: Some("1".to_owned()),
        series_section: Some("2".to_owned()),
        music_section: Some("3".to_owned()),
    };
    config
}

fn musicbrainz_at(server: &MockServer) -> Box<dyn MusicMetadataProviderCore> {
    let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("the base url parses");
    let config = MusicBrainzConfig::new(MUSICBRAINZ_USER_AGENT.to_owned())
        .expect("the user agent is accepted")
        .with_base_url(base);
    Box::new(MusicBrainzProvider::create(config).expect("the provider builds"))
}

struct EditionAlbum {
    artist: &'static str,
    artist_name: &'static str,
    release_group: &'static str,
    title: &'static str,
    first_release: &'static str,
    fixture: &'static str,
}

#[derive(Clone, Copy)]
struct EditionFile {
    name: &'static str,
    disc: u32,
    track: u32,
    title: &'static str,
    length_ms: u64,
    album: &'static str,
    album_artist: &'static str,
    release: Option<&'static str>,
    release_group: Option<&'static str>,
    recording: Option<&'static str>,
}

fn musicbrainz_fixture(name: &str) -> serde_json::Value {
    let path = format!(
        "{}/../../crates/cider-metadata/tests/fixtures/musicbrainz/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = fs::read_to_string(&path).expect("the MusicBrainz fixture reads");
    serde_json::from_str(&text).expect("the MusicBrainz fixture parses")
}

// A release-group search, the review pass's search of a row its candidates
// did not prove included, finds nothing.
async fn search_finds_nothing(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/ws/2/release-group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 0,
            "offset": 0,
            "release-groups": []
        })))
        .mount(server)
        .await;
}

// Serves `album`'s artist, its release group, its release browse, and each
// `(release, times)` lookup exactly `times` times.
async fn edition_musicbrainz(album: &EditionAlbum, lookups: &[(&str, u64)]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/artist/{}", album.artist)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": album.artist,
            "name": album.artist_name,
            "sort-name": album.artist_name,
            "type": "Person",
            "genres": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/release-group/{}", album.release_group)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": album.release_group,
            "title": album.title,
            "primary-type": "Album",
            "first-release-date": album.first_release,
            "releases": [{ "status": "Official" }]
        })))
        .mount(&server)
        .await;
    search_finds_nothing(&server).await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", album.release_group))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                "release_browse_{}",
                album.fixture
            ))),
        )
        .mount(&server)
        .await;
    for (release, times) in lookups {
        let fixture = format!("release_{}_{}", album.fixture, &release[..8]);
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release/{release}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&fixture)))
            .expect(*times)
            .mount(&server)
            .await;
    }
    server
}

fn stage_edition_folder(
    dir: &TempDir,
    album: &EditionAlbum,
    folder: &str,
    files: &[EditionFile],
) -> Vec<PathBuf> {
    let unit = dir
        .path()
        .join("music")
        .join(album.artist_name)
        .join(folder);
    fs::create_dir_all(&unit).expect("the album folder is created");
    files
        .iter()
        .map(|file| {
            let path = unit.join(file.name);
            media_files::write_tagged_flac(
                &path,
                Some(Duration::from_millis(file.length_ms)),
                &AudioTags {
                    disc: Some(file.disc),
                    track: Some(file.track),
                    title: Some(file.title),
                    artist: Some(file.album_artist),
                    genre: None,
                    album: Some(file.album),
                    album_artist: Some(file.album_artist),
                    release: file.release,
                    release_group: file.release_group,
                    recording: file.recording,
                },
            );
            path
        })
        .collect()
}

fn edition_candidate(album: &EditionAlbum) -> CandidateRef {
    candidate_ref(&format!("mbid:{}:{}", album.artist, album.release_group))
}

async fn album_release(storage: &Storage, album_id: i64) -> Option<String> {
    match storage
        .albums()
        .edition(album_id)
        .await
        .expect("the album's edition reads")
        .expect("the album exists")
    {
        AlbumEdition::Standard => None,
        AlbumEdition::Release(release) => Some(release.as_str().to_owned()),
    }
}

async fn recorded_slot(storage: &Storage, file: &Path) -> Option<(u16, u16)> {
    let recorded = storage
        .track_files()
        .by_path(file.to_str().expect("the staged path is UTF-8"))
        .await
        .expect("the track file lookup succeeds")?;
    storage
        .tracks()
        .by_id(recorded.track_id)
        .await
        .expect("the track lookup succeeds")
        .map(|track| (track.disc_number, track.track_number))
}

async fn recorded_track(storage: &Storage, file: &Path) -> Option<i64> {
    storage
        .track_files()
        .by_path(file.to_str().expect("the staged path is UTF-8"))
        .await
        .expect("the track file lookup succeeds")
        .map(|recorded| recorded.track_id)
}

fn write_flac_by(path: &Path, title: &str, artist: &str, album: &str) {
    media_files::write_tagged_flac(
        path,
        None,
        &AudioTags {
            track: Some(1),
            title: Some(title),
            artist: Some(artist),
            album: Some(album),
            ..AudioTags::default()
        },
    );
}

async fn pending_row(
    storage: &Storage,
    unit: &ScanUnit,
    media_type: ReviewMedia,
    parsed_guess: Option<ParsedGuess>,
) -> ScanReviewItem {
    storage
        .scan_review_items()
        .upsert(&NewScanReviewItem {
            media_type,
            path: unit.key.clone(),
            parsed_guess,
            candidates: "[]".to_owned(),
            created_at: 1_000,
        })
        .await
        .expect("enqueue review item")
}

fn candidate_ref(spelled: &str) -> CandidateRef {
    spelled
        .parse()
        .expect("a candidate id in its wire spelling")
}

fn show_candidate() -> CandidateRef {
    candidate_ref(&format!("tvdb:{SHOW_TVDB}"))
}

fn stored_listing<S: AsRef<str>>(ids: &[S]) -> String {
    ids.iter()
        .map(|id| serde_json::json!({ "id": id.as_ref(), "title": "", "score": 1.0 }))
        .collect::<serde_json::Value>()
        .to_string()
}

#[tokio::test]
async fn a_missing_default_profile_is_a_configuration_error() {
    let (pipeline, storage, _dir) = music_harness().await;
    let music = storage
        .quality_profiles()
        .list()
        .await
        .expect("the quality profiles read from storage")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("a seeded music profile");
    storage
        .quality_profiles()
        .delete(music.id)
        .await
        .expect("the unreferenced music profile deletes");

    let answer = pipeline.default_quality_profile(MediaType::Music).await;

    assert!(
        matches!(answer, Err(ScanError::Config(ref reason)) if reason == "no music quality profile configured"),
        "a media type with no quality profile is a configuration error: {answer:?}",
    );
}

#[tokio::test]
async fn a_music_scan_with_no_music_profile_fails_as_a_configuration_error() {
    let (pipeline, storage, dir) = music_harness().await;
    let music = storage
        .quality_profiles()
        .default_for(MediaType::Music)
        .await
        .expect("the default lookup reads storage")
        .expect("a seeded music profile");
    storage
        .quality_profiles()
        .delete(music)
        .await
        .expect("the unreferenced music profile deletes");
    let unit = stage_album_unit(&dir, MUSIC_ALBUM, 2020, RELEASE_GROUP_MB);

    let answer = pipeline.process(&unit, 1_000).await;

    assert!(
        matches!(answer, Err(ScanError::Config(ref reason)) if reason == "no music quality profile configured"),
        "a confident unit whose artist add needs the missing profile fails the scan as a configuration error: {answer:?}",
    );
}
