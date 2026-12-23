#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use cider_api::test_util::{bearer, cookie, seed_admin_key, seed_session, seed_user, send};
use cider_api::{PlexLinkError, PlexLinkView, PlexLinks, PlexTitle, RouterDeps, build_router};
use cider_core::{MediaType, QualityTier, ReleaseType, Role, TmdbId, TvdbId};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{NewAlbum, NewEpisode, NewSeason, NewTrack, NewTrackFile, Storage};
use serde_json::{Value, json};

const MOVIE: u32 = 603;
const SERIES: u32 = 81189;

#[tokio::test]
async fn each_kind_of_title_is_looked_for_by_what_names_it_in_plex() {
    let library = Library::of(Answer::Listed).await;
    library.fill().await;
    let ids = library.ids;

    for (uri, asked) in [
        (
            format!("/api/movies/{}/plex-link", ids.movie),
            PlexTitle::Movie {
                id: ids.movie,
                tmdb_id: tmdb(),
            },
        ),
        (
            format!("/api/series/{}/plex-link", ids.series),
            PlexTitle::Series {
                id: ids.series,
                tvdb_id: tvdb(),
            },
        ),
        (
            format!("/api/artists/{}/plex-link", ids.artist),
            PlexTitle::Artist { id: ids.artist },
        ),
        (
            format!("/api/albums/{}/plex-link", ids.album),
            PlexTitle::Album { id: ids.album },
        ),
    ] {
        let answer = library.as_admin(&uri).await;

        assert_eq!((StatusCode::OK, listed()), answer, "{uri}");
        assert_eq!(vec![asked], library.asked(), "{uri}");
    }
    for (uri, asked) in [
        (
            portal_movie(),
            PlexTitle::Movie {
                id: ids.movie,
                tmdb_id: tmdb(),
            },
        ),
        (
            portal_series(),
            PlexTitle::Series {
                id: ids.series,
                tvdb_id: tvdb(),
            },
        ),
    ] {
        let answer = library.as_member(&uri).await;

        assert_eq!((StatusCode::OK, listed()), answer, "{uri}");
        assert_eq!(vec![asked], library.asked(), "{uri}");
    }
}

#[tokio::test]
async fn a_title_with_nothing_on_disk_reads_as_an_unknown_one_and_plex_is_not_asked() {
    let library = Library::of(Answer::Listed).await;
    let ids = library.ids;

    for (uri, unknown) in [
        (
            format!("/api/movies/{}/plex-link", ids.movie),
            "/api/movies/999/plex-link",
        ),
        (
            format!("/api/series/{}/plex-link", ids.series),
            "/api/series/999/plex-link",
        ),
        (
            format!("/api/artists/{}/plex-link", ids.artist),
            "/api/artists/999/plex-link",
        ),
        (
            format!("/api/albums/{}/plex-link", ids.album),
            "/api/albums/999/plex-link",
        ),
    ] {
        let answer = library.as_admin(&uri).await;

        assert_eq!(StatusCode::NOT_FOUND, answer.0, "{uri}");
        assert_eq!(library.as_admin(unknown).await, answer, "{uri}");
    }
    for (uri, unknown) in [
        (portal_movie(), "/api/request/browse/movies/999/plex-link"),
        (portal_series(), "/api/request/browse/series/999/plex-link"),
    ] {
        let answer = library.as_member(&uri).await;

        assert_eq!(StatusCode::NOT_FOUND, answer.0, "{uri}");
        assert_eq!(library.as_member(unknown).await, answer, "{uri}");
    }
    assert_eq!(Vec::<PlexTitle>::new(), library.asked());
}

#[tokio::test]
async fn a_title_plex_does_not_open_says_why() {
    for (answer, body) in [
        (Answer::NotListedYet, json!({ "kind": "not_listed_yet" })),
        (Answer::NotListed, json!({ "kind": "not_listed" })),
        (Answer::NotConnected, json!({ "kind": "not_connected" })),
    ] {
        let library = Library::of(answer).await;
        library.fill().await;

        assert_eq!(
            (StatusCode::OK, body),
            library.as_member(&portal_movie()).await,
        );
    }
}

#[tokio::test]
async fn a_plex_failure_is_a_502_that_says_nothing_of_it() {
    let library = Library::of(Answer::Failed).await;
    library.fill().await;

    let (status, body) = library.as_member(&portal_movie()).await;

    assert_eq!(StatusCode::BAD_GATEWAY, status);
    assert_eq!("upstream", body["code"], "{body}");
    assert!(!body.to_string().contains("refused the token"), "{body}");
}

#[tokio::test]
async fn the_library_s_routes_take_an_admin_alone_and_the_portal_s_any_account() {
    let library = Library::of(Answer::Listed).await;
    library.fill().await;
    let ids = library.ids;
    let key = seed_admin_key(&library.storage).await;

    let as_whom = async |uri: &str| {
        let mut statuses = Vec::new();
        for headers in [
            vec![],
            vec![cookie(&library.member)],
            vec![bearer(&key)],
            vec![cookie(&library.admin)],
        ] {
            statuses.push(send(&library.router, "GET", uri, &headers, None).await.0);
        }
        statuses
    };

    for uri in [
        format!("/api/movies/{}/plex-link", ids.movie),
        format!("/api/series/{}/plex-link", ids.series),
        format!("/api/artists/{}/plex-link", ids.artist),
        format!("/api/albums/{}/plex-link", ids.album),
    ] {
        assert_eq!(
            vec![
                StatusCode::UNAUTHORIZED,
                StatusCode::FORBIDDEN,
                StatusCode::OK,
                StatusCode::OK,
            ],
            as_whom(&uri).await,
            "{uri}: nobody, a member's session, an api key, an admin's session",
        );
    }
    for uri in [portal_movie(), portal_series()] {
        assert_eq!(
            vec![
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
                StatusCode::UNAUTHORIZED,
                StatusCode::OK,
            ],
            as_whom(&uri).await,
            "{uri}: nobody, a member's session, an api key, an admin's session",
        );
    }
}

fn tmdb() -> TmdbId {
    TmdbId::try_from(MOVIE).expect("a TMDB id")
}

fn tvdb() -> TvdbId {
    TvdbId::try_from(SERIES).expect("a TVDB id")
}

fn portal_movie() -> String {
    format!("/api/request/browse/movies/{MOVIE}/plex-link")
}

fn portal_series() -> String {
    format!("/api/request/browse/series/{SERIES}/plex-link")
}

fn listed() -> Value {
    json!({ "kind": "listed", "web_url": "https://web", "app_url": "plex://app" })
}

#[derive(Clone, Copy)]
enum Answer {
    Listed,
    NotListedYet,
    NotListed,
    NotConnected,
    Failed,
}

struct FakePlex {
    answer: Answer,
    asked: Mutex<Vec<PlexTitle>>,
}

#[async_trait]
impl PlexLinks for FakePlex {
    async fn link(&self, title: PlexTitle) -> Result<PlexLinkView, PlexLinkError> {
        self.asked.lock().expect("the titles asked for").push(title);
        match self.answer {
            Answer::Listed => Ok(PlexLinkView::Listed {
                web_url: "https://web".to_owned(),
                app_url: "plex://app".to_owned(),
            }),
            Answer::NotListedYet => Ok(PlexLinkView::NotListedYet),
            Answer::NotListed => Ok(PlexLinkView::NotListed),
            Answer::NotConnected => Ok(PlexLinkView::NotConnected),
            Answer::Failed => Err(PlexLinkError::Plex("it refused the token".to_owned())),
        }
    }
}

#[derive(Clone, Copy)]
struct Ids {
    movie: i64,
    series: i64,
    artist: i64,
    album: i64,
}

// One title of each kind, with nothing on disk until it is filled.
struct Library {
    storage: Storage,
    router: axum::Router,
    plex: Arc<FakePlex>,
    ids: Ids,
    admin: String,
    member: String,
    _db: TestStorage,
}

impl Library {
    async fn of(answer: Answer) -> Self {
        let db = storage().await;
        let storage = db.storage.clone();
        let plex = Arc::new(FakePlex {
            answer,
            asked: Mutex::new(Vec::new()),
        });
        let (router, _token) = build_router(RouterDeps {
            plex_links: Arc::<FakePlex>::clone(&plex),
            ..RouterDeps::for_tests(storage.clone())
        });
        let session = async |name, role| {
            let id = seed_user(&storage, name, "pw", role).await;
            seed_session(&storage, id).await.0
        };
        Self {
            ids: titles(&storage).await,
            admin: session("admin", Role::Admin).await,
            member: session("someone", Role::User).await,
            storage,
            router,
            plex,
            _db: db,
        }
    }

    async fn as_admin(&self, uri: &str) -> (StatusCode, Value) {
        send(&self.router, "GET", uri, &[cookie(&self.admin)], None).await
    }

    async fn as_member(&self, uri: &str) -> (StatusCode, Value) {
        send(&self.router, "GET", uri, &[cookie(&self.member)], None).await
    }

    // The titles Plex was asked for since the last look.
    fn asked(&self) -> Vec<PlexTitle> {
        std::mem::take(&mut *self.plex.asked.lock().expect("the titles asked for"))
    }

    async fn fill(&self) {
        let Ids {
            movie,
            series,
            album,
            ..
        } = self.ids;
        self.storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie,
                "/movies/1.mkv".to_owned(),
                1,
                QualityTier::BluRay1080p,
                at(2),
            ))
            .await
            .expect("a movie file");
        self.episode_with_file(series).await;
        self.track_with_file(album).await;
    }

    async fn episode_with_file(&self, series_id: i64) {
        let season = self
            .storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("a season");
        let episode = self
            .storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id: season.id,
                number: 1,
                absolute_number: None,
                title: None,
                aired_at: Some(at(1)),
                monitored: true,
            })
            .await
            .expect("an episode");
        let file = self
            .storage
            .episode_files()
            .create(&test_util::episode_file(
                "/tv/1.mkv".to_owned(),
                1,
                None,
                None,
                at(2),
            ))
            .await
            .expect("an episode file");
        self.storage
            .episode_files()
            .attach(file.id, &[episode.id])
            .await
            .expect("the file backs its episode");
    }

    async fn track_with_file(&self, album_id: i64) {
        let track = self
            .storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "One".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("a track");
        self.storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: "/music/1.flac".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(2),
                grab_id: None,
            })
            .await
            .expect("a track file");
    }
}

async fn titles(storage: &Storage) -> Ids {
    let placed = async |media, root| Placement::on_seeded_profile(storage, media, root).await;
    let movies = placed(MediaType::Movies, "/movies").await;
    let tv = placed(MediaType::Tv, "/tv").await;
    let music = placed(MediaType::Music, "/music").await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")[0]
        .id;
    let artist = storage
        .artists()
        .create(&test_util::new_artist("Orbit", music, metadata))
        .await
        .expect("an artist")
        .id;
    Ids {
        movie: storage
            .movies()
            .create(&test_util::new_movie(MOVIE, "Orbit", movies))
            .await
            .expect("a movie")
            .id,
        series: storage
            .series()
            .create(&test_util::new_series(SERIES, "Orbit", tv))
            .await
            .expect("a series")
            .id,
        artist,
        album: storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist,
                mb_id: None,
                title: "Ascent".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("an album")
            .id,
    }
}
