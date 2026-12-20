//! `/api/download-settings` route tests.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cider_api::RouterDeps;
use cider_api::test_util::AdminApi;
use cider_core::{
    MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType, SeriesStatus, TmdbId,
    TvdbId,
};
use cider_storage::test_util::{at, episode_file, movie_file, track_file};
use cider_storage::{
    ActivitySubject, AutoUnmonitorReason, DownloadSettingsUpdate, NewAlbum, NewArtist, NewEpisode,
    NewMovie, NewQualityProfile, NewRootFolder, NewSeason, NewSeries, NewTrack, Storage,
};
use cider_test_support::activity_events::swept_subjects;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const APPLY_CUTOFF: &str = "/api/download-settings/apply-cutoff";
const DRY_RUN: &str = "/api/download-settings/apply-cutoff?dry_run=true";

// The `monitored` flags [`Library::monitored`] reads once the sweep applied: what is at its cutoff goes off, the rest stays on.
const AFTER_APPLY: [bool; 10] = [
    false, true, false, false, false, true, false, true, false, true,
];

// The metadata profile migration 0001 seeds for music.
const SEEDED_METADATA_PROFILE: i64 = 1;

async fn serve() -> AdminApi {
    AdminApi::over(RouterDeps::for_tests).await
}

#[tokio::test]
async fn get_returns_the_seeded_default() {
    let h = serve().await;
    let (status, body) = h.request("GET", "/api/download-settings", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        json!({
            "unmonitor_at_cutoff": true,
            "updated_at": null,
        }),
        body,
        "the seed unmonitors at the cutoff and was never edited",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_flips_the_switch_and_persists() {
    let h = serve().await;
    let (status, stored) = h
        .request(
            "PUT",
            "/api/download-settings",
            Some(json!({ "unmonitor_at_cutoff": false })),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(json!(false), stored["unmonitor_at_cutoff"]);
    let (status, reread) = h.request("GET", "/api/download-settings", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(stored, reread, "GET reflects the stored switch");
    h.storage.close().await;
}

#[tokio::test]
async fn put_without_the_unmonitor_switch_is_400() {
    let h = serve().await;
    let (status, _body) = h
        .request("PUT", "/api/download-settings", Some(json!({})))
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "the whole-row PUT names every field"
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_with_unknown_field_is_400() {
    let h = serve().await;
    let (status, _body) = h
        .request(
            "PUT",
            "/api/download-settings",
            Some(json!({
                "unmonitor_at_cutoff": false,
                "surprise": 1,
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status, "deny_unknown_fields");
    let (_, reread) = h.request("GET", "/api/download-settings", None).await;
    assert_eq!(
        json!(true),
        reread["unmonitor_at_cutoff"],
        "the rejected PUT never reached storage",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn put_naming_the_removed_remove_imported_switch_is_400() {
    let h = serve().await;
    let (status, _body) = h
        .request(
            "PUT",
            "/api/download-settings",
            Some(json!({
                "remove_imported_from_client": false,
                "unmonitor_at_cutoff": false,
            })),
        )
        .await;
    let (_, reread) = h.request("GET", "/api/download-settings", None).await;
    assert_eq!(
        (StatusCode::BAD_REQUEST, json!(true)),
        (status, reread["unmonitor_at_cutoff"].clone()),
        "no switch gates removing an imported download any more, so a PUT naming it is \
         refused as an unknown field and never reaches storage",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn download_settings_routes_require_authentication() {
    let h = serve().await;
    let mut statuses = Vec::new();
    for (method, uri) in [
        ("GET", "/api/download-settings"),
        ("POST", DRY_RUN),
        ("POST", APPLY_CUTOFF),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("request");
        let resp = h.router.clone().oneshot(request).await.expect("response");
        statuses.push(resp.status());
    }
    assert_eq!(vec![StatusCode::UNAUTHORIZED; 3], statuses);
    h.storage.close().await;
}

#[tokio::test]
async fn a_dry_run_counts_what_is_at_its_cutoff_and_changes_nothing() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;

    let (status, body) = h.request("POST", DRY_RUN, None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({ "sweep_id": null, "movies": 1, "episodes": 3, "seasons": 1, "albums": 1 }),
            vec![true; 10],
        ),
        (status, body, library.monitored(&h.storage).await),
        "the movie, three episodes, the ended series' season and the album at their cutoff \
         are counted, and nothing is unmonitored",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_dry_run_leaves_out_what_is_already_unmonitored() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;
    for subject in [
        ActivitySubject::Movie(library.movie_at_cutoff),
        ActivitySubject::Episode(library.ended_episodes[0]),
        ActivitySubject::Season(library.ended_season),
        ActivitySubject::Album(library.album_at_cutoff),
    ] {
        h.storage
            .activity_events()
            .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(5_000))
            .await
            .expect("unmonitor");
    }

    let (status, body) = h.request("POST", DRY_RUN, None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!({ "sweep_id": null, "movies": 0, "episodes": 2, "seasons": 0, "albums": 0 }),
        ),
        (status, body),
        "an item at its cutoff that is already unmonitored is not counted, so the confirm \
         shows only what the apply would change",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn applying_unmonitors_exactly_the_dry_run_set_with_one_event_each() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;
    let (_, dry_run) = h.request("POST", DRY_RUN, None).await;

    let (status, applied) = h.request("POST", APPLY_CUTOFF, None).await;

    let sweep_id = applied["sweep_id"].as_str().expect("a sweep id").to_owned();
    let counts =
        |body: &Value| ["movies", "episodes", "seasons", "albums"].map(|field| body[field].clone());
    assert_eq!(
        (
            StatusCode::OK,
            counts(&dry_run),
            library.at_cutoff_subjects(),
            AFTER_APPLY.to_vec(),
        ),
        (
            status,
            counts(&applied),
            swept_subjects(&h.storage, &sweep_id).await,
            library.monitored(&h.storage).await,
        ),
        "the apply flips what the dry run counted, writing one cutoff_sweep event with \
         the sweep id per flip; the items below their cutoff and the continuing series' \
         season stay monitored",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn a_misspelt_dry_run_is_400_and_changes_nothing() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;

    let (status, _) = h
        .request("POST", &format!("{APPLY_CUTOFF}?dryrun=true"), None)
        .await;

    assert_eq!(
        (StatusCode::BAD_REQUEST, vec![true; 10]),
        (status, library.monitored(&h.storage).await),
        "an unknown query key is refused rather than read as an apply",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn applying_the_cutoff_needs_only_the_switch() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;

    let (dry_run, _) = h.request("POST", DRY_RUN, None).await;
    let (apply, _) = h.request("POST", APPLY_CUTOFF, None).await;

    assert_eq!(
        (StatusCode::OK, StatusCode::OK, AFTER_APPLY.to_vec()),
        (dry_run, apply, library.monitored(&h.storage).await),
        "on a fresh database with the switch on, the count and the apply both run",
    );
    h.storage.close().await;
}

#[tokio::test]
async fn applying_is_409_while_the_switch_is_off() {
    let h = serve().await;
    let library = Library::seed(&h.storage).await;
    h.storage
        .download_settings()
        .put(
            &DownloadSettingsUpdate {
                unmonitor_at_cutoff: false,
            },
            1,
        )
        .await
        .expect("switch off");

    let (dry_run, _) = h.request("POST", DRY_RUN, None).await;
    let (apply, _) = h.request("POST", APPLY_CUTOFF, None).await;

    assert_eq!(
        (StatusCode::CONFLICT, StatusCode::CONFLICT, vec![true; 10]),
        (dry_run, apply, library.monitored(&h.storage).await),
        "the sweep applies the operator's rule, so it is refused while the rule is off",
    );
    h.storage.close().await;
}

// Profiles rank 1080p over 720p (cutoff 1080p) and FLAC over MP3 320 (cutoff FLAC).
struct Library {
    movie_at_cutoff: i64,
    movie_below: i64,
    ended_season: i64,
    ended_episodes: [i64; 2],
    continuing_season: i64,
    continuing_episode: i64,
    continuing_episode_below: i64,
    album_at_cutoff: i64,
    album_unclassified: i64,
}

impl Library {
    async fn seed(storage: &Storage) -> Self {
        let movies = Placement::new(
            storage,
            MediaType::Movies,
            vec![QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        )
        .await;
        let tv = Placement::new(
            storage,
            MediaType::Tv,
            vec![QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        )
        .await;
        let music = Placement::new(
            storage,
            MediaType::Music,
            vec![QualityTier::Flac, QualityTier::Mp3_320],
            QualityTier::Flac,
        )
        .await;
        let (ended_season, ended) = series(
            storage,
            &tv,
            81_189,
            SeriesStatus::Ended,
            &[QualityTier::WebDl1080p, QualityTier::WebDl1080p],
        )
        .await;
        let (continuing_season, continuing) = series(
            storage,
            &tv,
            121_361,
            SeriesStatus::Continuing,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
        )
        .await;
        let artist = artist(storage, &music).await;
        Self {
            movie_at_cutoff: movie(storage, &movies, 603, QualityTier::WebDl1080p).await,
            movie_below: movie(storage, &movies, 604, QualityTier::WebDl720p).await,
            ended_season,
            ended_episodes: [ended[0], ended[1]],
            continuing_season,
            continuing_episode: continuing[0],
            continuing_episode_below: continuing[1],
            album_at_cutoff: album(
                storage,
                artist,
                "OK Computer",
                &[Some(QualityTier::Flac); 2],
            )
            .await,
            album_unclassified: album(storage, artist, "Kid A", &[Some(QualityTier::Flac), None])
                .await,
        }
    }

    fn at_cutoff_subjects(&self) -> Vec<(String, i64)> {
        [
            ("movie", self.movie_at_cutoff),
            ("episode", self.ended_episodes[0]),
            ("episode", self.ended_episodes[1]),
            ("season", self.ended_season),
            ("episode", self.continuing_episode),
            ("album", self.album_at_cutoff),
        ]
        .map(|(kind, id)| (kind.to_owned(), id))
        .to_vec()
    }

    // The `monitored` flag of every seeded item: the movies, the ended series' season and episodes, the continuing series' season and episodes, then the albums.
    async fn monitored(&self, storage: &Storage) -> Vec<bool> {
        let mut flags = Vec::new();
        for movie in [self.movie_at_cutoff, self.movie_below] {
            flags.push(
                storage
                    .movies()
                    .by_id(movie)
                    .await
                    .expect("read movie")
                    .expect("movie row")
                    .movie
                    .monitored,
            );
        }
        flags.push(season_monitored(storage, self.ended_season).await);
        for episode in self.ended_episodes {
            flags.push(episode_monitored(storage, episode).await);
        }
        flags.push(season_monitored(storage, self.continuing_season).await);
        for episode in [self.continuing_episode, self.continuing_episode_below] {
            flags.push(episode_monitored(storage, episode).await);
        }
        for album in [self.album_at_cutoff, self.album_unclassified] {
            flags.push(
                storage
                    .albums()
                    .by_id(album)
                    .await
                    .expect("read album")
                    .expect("album row")
                    .monitored,
            );
        }
        flags
    }
}

struct Placement {
    root_folder_id: i64,
    quality_profile_id: i64,
}

impl Placement {
    async fn new(
        storage: &Storage,
        media_type: MediaType,
        preferred_order: Vec<QualityTier>,
        cutoff: QualityTier,
    ) -> Self {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: format!("/library/{}", media_type.as_str()),
                media_type,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: format!("{} cutoff profile", media_type.as_str()),
                    media_type,
                    allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
                    preferred_order,
                    upgrade_allowed: true,
                    cutoff,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("quality profile");
        Self {
            root_folder_id: root.id,
            quality_profile_id: profile.id,
        }
    }
}

async fn movie(storage: &Storage, placement: &Placement, tmdb: u32, quality: QualityTier) -> i64 {
    let movie_id = storage
        .movies()
        .create(&NewMovie {
            tmdb_id: TmdbId::try_from(tmdb).expect("tmdb id"),
            imdb_id: None,
            title: format!("Movie {tmdb}"),
            original_title: None,
            original_language: None,
            year: Some(1999),
            runtime_minutes: None,
            overview: None,
            genres: Vec::new(),
            poster_url: None,
            backdrop_url: None,
            monitored: true,
            root_folder_id: placement.root_folder_id,
            quality_profile_id: placement.quality_profile_id,
            in_cinemas_at: None,
            digital_release_at: Some(at(1_000)),
            physical_release_at: None,
            added_at: at(2_000),
        })
        .await
        .expect("movie")
        .id;
    storage
        .movie_files()
        .insert(&movie_file(
            movie_id,
            format!("/library/movies/{tmdb}.mkv"),
            1,
            quality,
            at(3_000),
        ))
        .await
        .expect("movie file");
    movie_id
}

async fn series(
    storage: &Storage,
    placement: &Placement,
    tvdb: u32,
    status: SeriesStatus,
    files: &[QualityTier],
) -> (i64, Vec<i64>) {
    let series = storage
        .series()
        .create(&NewSeries {
            tvdb_id: TvdbId::try_from(tvdb).expect("tvdb id"),
            tmdb_id: None,
            imdb_id: None,
            title: format!("Series {tvdb}"),
            original_title: None,
            original_language: None,
            year: Some(2008),
            status,
            overview: None,
            network: None,
            poster_url: None,
            backdrop_url: None,
            quality_profile_id: placement.quality_profile_id,
            root_folder_id: placement.root_folder_id,
            path: None,
            added_at: at(1),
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
    let mut episode_ids = Vec::new();
    for (number, quality) in (1_u16..).zip(files) {
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number,
                absolute_number: Some(number),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("episode");
        let file = storage
            .episode_files()
            .create(&episode_file(
                format!("/library/tv/{tvdb}/S01E{number:02}.mkv"),
                1,
                Some(*quality),
                None,
                at(300),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episode.id])
            .await
            .expect("attach episode file");
        episode_ids.push(episode.id);
    }
    (season.id, episode_ids)
}

async fn artist(storage: &Storage, placement: &Placement) -> i64 {
    storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Radiohead".to_owned(),
            sort_name: "Radiohead".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: SEEDED_METADATA_PROFILE,
            quality_profile_id: placement.quality_profile_id,
            root_folder_id: placement.root_folder_id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist")
        .id
}

async fn album(
    storage: &Storage,
    artist_id: i64,
    title: &str,
    files: &[Option<QualityTier>],
) -> i64 {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    for (number, quality) in (1_u16..).zip(files) {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms: None,
            })
            .await
            .expect("track");
        storage
            .track_files()
            .insert(&track_file(
                track.id,
                format!("/library/music/{title}/{number:02}.flac"),
                1,
                *quality,
                None,
                at(300),
            ))
            .await
            .expect("track file");
    }
    album.id
}

async fn season_monitored(storage: &Storage, season_id: i64) -> bool {
    storage
        .seasons()
        .by_id(season_id)
        .await
        .expect("read season")
        .expect("season row")
        .monitored
}

async fn episode_monitored(storage: &Storage, episode_id: i64) -> bool {
    storage
        .episodes()
        .by_id(episode_id)
        .await
        .expect("read episode")
        .expect("episode row")
        .monitored
}
