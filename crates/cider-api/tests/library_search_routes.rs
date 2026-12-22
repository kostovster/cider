#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::http::StatusCode;
use cider_api::movie_routes::test_fake::FakeMovieLibrary;
use cider_api::music_routes::test_fake::FakeArtistLibrary;
use cider_api::series_routes::test_fake::FakeSeriesLibrary;
use cider_api::test_util::{bearer, seed_admin_key, send};
use cider_api::{ArtistLibrary, MovieLibrary, RouterDeps, SeriesLibrary, build_router};
use cider_core::{Artist, MediaType, Movie, QualityTier, ReleaseType, Series};
use cider_storage::repo::{NewEpisode, NewSeason};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{AlbumCounts, MovieFilter, NewAlbum, NewTrack, SeriesFilter, Storage};
use serde_json::{Value, json};

const SEEDED_METADATA_PROFILE: i64 = 1;

#[tokio::test]
async fn finds_an_artist_typed_without_accents() {
    let library = Library::empty().await;
    library.artist("Lindstrøm").await;
    library.artist("Todd Terje").await;

    assert_eq!(
        vec![hit("exact", false, "artist", "Lindstrøm")],
        library.search("lindstrom").await,
    );
}

#[tokio::test]
async fn matches_artist_and_title_together() {
    let library = Library::empty().await;
    let kaskade = library.artist("Kaskade").await;
    library.album(&kaskade, "Strobelite Seduction").await;
    library.album(&kaskade, "Fire & Ice").await;

    assert_eq!(
        (
            vec![hit("words", false, "album", "Strobelite Seduction")],
            vec![hit("exact", false, "album", "Fire & Ice")],
        ),
        (
            library.search("kaskade strobelite").await,
            library.search("fire and ice kaskade").await,
        ),
    );
}

#[tokio::test]
async fn an_exact_album_past_the_first_eight_by_name_is_listed() {
    let library = Library::empty().await;
    let artist = library.artist("Caribou").await;
    for number in 0..10 {
        library.album(&artist, &format!("A Home {number}")).await;
    }
    library.album(&artist, "Home").await;

    assert_eq!(
        Some(hit("exact", false, "album", "Home")),
        library.search("home").await.into_iter().next(),
    );
}

#[tokio::test]
async fn a_held_album_goes_before_a_listed_one() {
    let library = Library::empty().await;
    let zero_7 = library.artist("Zero 7").await;
    let caribou = library.artist("Caribou").await;
    library.album(&zero_7, "Home").await;
    let held = library.album(&caribou, "Home").await;
    library.track_with_file(held).await;

    assert_eq!(
        vec![
            hit("exact", true, "album", "Home"),
            hit("exact", false, "album", "Home"),
        ],
        library.search("home").await,
    );
}

#[tokio::test]
async fn a_series_is_listed_beside_many_albums() {
    let library = Library::empty().await;
    let artist = library.artist("Various").await;
    for number in 0..10 {
        let held = library.album(&artist, &format!("House {number}")).await;
        library.track_with_file(held).await;
    }
    library.series("House of the Dragon").await;
    library.movie("House").await;

    let kinds: Vec<Value> = library
        .search("house")
        .await
        .into_iter()
        .map(|hit| hit["kind"].clone())
        .collect();

    assert_eq!(
        json!([
            "movie", "series", "album", "album", "album", "album", "album", "album"
        ]),
        Value::Array(kinds),
    );
}

#[tokio::test]
async fn serves_at_most_six_of_a_kind() {
    let library = Library::empty().await;
    for number in 0..8 {
        library.movie(&format!("Star {number}")).await;
    }

    assert_eq!(
        (0..6)
            .map(|number| hit("starts", false, "movie", &format!("Star {number}")))
            .collect::<Vec<_>>(),
        library.search("star").await,
    );
}

#[tokio::test]
async fn a_file_on_disk_makes_a_movie_a_series_and_an_artist_held() {
    let library = Library::empty().await;
    let movie = library.movie("Orbit").await;
    library.movie_file(movie.id).await;
    let series = library.series("Orbit").await;
    library.episode_with_file(series.id).await;
    let artist = library.artist("Orbit").await;
    let album = library.album(&artist, "Ascent").await;
    library.track_with_file(album).await;
    library.movie("Orbit Two").await;

    assert_eq!(
        vec![
            hit("exact", true, "movie", "Orbit"),
            hit("exact", true, "series", "Orbit"),
            hit("exact", true, "artist", "Orbit"),
            hit("starts", false, "movie", "Orbit Two"),
            hit("words", true, "album", "Ascent"),
        ],
        library.search("orbit").await,
    );
}

#[tokio::test]
async fn blank_words_match_nothing() {
    let library = Library::empty().await;
    library.movie("Orbit").await;

    assert_eq!(
        (Vec::<Value>::new(), Vec::<Value>::new()),
        (library.search("").await, library.search("%20%20").await),
    );
}

#[tokio::test]
async fn a_library_that_is_off_adds_nothing_and_fails_nothing() {
    let library = Library::empty().await;
    library.movie("Orbit").await;
    library.series("Orbit").await;
    let artist = library.artist("Orbit").await;
    library.album(&artist, "Orbit").await;

    let without = [
        library
            .search_over("orbit", |deps| RouterDeps {
                movies: None,
                ..deps
            })
            .await,
        library
            .search_over("orbit", |deps| RouterDeps {
                series: None,
                ..deps
            })
            .await,
        library
            .search_over("orbit", |deps| RouterDeps {
                artists: None,
                ..deps
            })
            .await,
    ];

    assert_eq!(
        [
            json!(["series", "artist", "album"]),
            json!(["movie", "artist", "album"]),
            json!(["movie", "series"]),
        ],
        without.map(|hits| hits
            .into_iter()
            .map(|hit| hit["kind"].clone())
            .collect::<Value>()),
    );
}

#[tokio::test]
async fn each_hit_reads_as_its_list_serves_it() {
    let library = Library::empty().await;
    library.movie("Orbit").await;
    let series = library.series("Orbit").await;
    library.episode_with_file(series.id).await;
    let artist = library.artist("Orbit").await;
    let held = library.album(&artist, "Orbit").await;
    library.track_with_file(held).await;
    let router = library.router(|deps| deps).await;

    let mut listed = Vec::new();
    for (kind, list) in [
        ("movie", "/api/movies"),
        ("series", "/api/series"),
        ("artist", "/api/artists"),
        ("album", "/api/albums"),
    ] {
        let (status, rows) = library.get(&router, list).await;
        assert_eq!(StatusCode::OK, status, "{list} answers");
        let mut row = rows[0].clone();
        row["kind"] = json!(kind);
        listed.push(row);
    }
    let (_, hits) = library.get(&router, "/api/library/search?q=orbit").await;

    assert_eq!(
        listed,
        hits.as_array()
            .expect("a list of hits")
            .iter()
            .map(|hit| hit["title"].clone())
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn only_an_admin_searches_the_library() {
    let library = Library::empty().await;
    let router = library.router(|deps| deps).await;

    let (status, _) = send(&router, "GET", "/api/library/search?q=orbit", &[], None).await;

    assert_eq!(StatusCode::UNAUTHORIZED, status);
}

fn hit(matched: &str, held: bool, kind: &str, title: &str) -> Value {
    json!({ "match": matched, "held": held, "kind": kind, "title": title })
}

struct Library {
    storage: Storage,
    key: String,
    movies: Placement,
    tv: Placement,
    music: Placement,
    provider_ids: AtomicU32,
    _db: TestStorage,
}

impl Library {
    async fn empty() -> Self {
        let db = storage().await;
        let storage = db.storage.clone();
        let placed =
            async |media_type, root| Placement::on_seeded_profile(&storage, media_type, root).await;
        Self {
            key: seed_admin_key(&storage).await,
            movies: placed(MediaType::Movies, "/library/movies").await,
            tv: placed(MediaType::Tv, "/library/tv").await,
            music: placed(MediaType::Music, "/library/music").await,
            provider_ids: AtomicU32::new(1),
            storage,
            _db: db,
        }
    }

    // The ports answer for what the database holds, as the running libraries do.
    async fn router<F>(&self, change: F) -> axum::Router
    where
        F: FnOnce(RouterDeps) -> RouterDeps + Send,
    {
        let mut movies = FakeMovieLibrary::default();
        for tracked in self
            .storage
            .movies()
            .list(&MovieFilter::default())
            .await
            .expect("the movies")
        {
            if let Some(imported) = tracked.last_imported_at {
                movies = movies.seed_last_imported(tracked.movie.id, imported);
            }
            movies = movies.seed_movie(tracked.movie);
        }
        let mut series = FakeSeriesLibrary::default();
        for row in self
            .storage
            .series()
            .list(&SeriesFilter::default())
            .await
            .expect("the series")
        {
            series = series.seed_series(row);
        }
        let mut artists = FakeArtistLibrary::default();
        for row in self.storage.artists().list().await.expect("the artists") {
            artists = artists
                .seed_album_counts(
                    row.id,
                    AlbumCounts {
                        total: 1,
                        monitored: 1,
                        held: 1,
                        complete: 1,
                    },
                )
                .seed_artist(row);
        }
        let deps = RouterDeps {
            movies: Some::<Arc<dyn MovieLibrary>>(Arc::new(movies)),
            series: Some::<Arc<dyn SeriesLibrary>>(Arc::new(series)),
            artists: Some::<Arc<dyn ArtistLibrary>>(Arc::new(artists)),
            ..RouterDeps::for_tests(self.storage.clone())
        };
        build_router(change(deps)).0
    }

    async fn get(&self, router: &axum::Router, uri: &str) -> (StatusCode, Value) {
        send(router, "GET", uri, &[bearer(&self.key)], None).await
    }

    async fn search(&self, typed: &str) -> Vec<Value> {
        self.search_over(typed, |deps| deps).await
    }

    async fn search_over<F>(&self, typed: &str, change: F) -> Vec<Value>
    where
        F: FnOnce(RouterDeps) -> RouterDeps + Send,
    {
        let router = self.router(change).await;
        let uri = format!("/api/library/search?q={}", typed.replace(' ', "%20"));
        let (status, hits) = self.get(&router, &uri).await;
        assert_eq!(StatusCode::OK, status, "the search answers: {hits}");
        hits.as_array()
            .expect("a list of hits")
            .iter()
            .map(|found| {
                let title = &found["title"];
                json!({
                    "match": found["match"],
                    "held": found["held"],
                    "kind": title["kind"],
                    "title": title.get("name").or_else(|| title.get("title")),
                })
            })
            .collect()
    }

    async fn movie(&self, title: &str) -> Movie {
        self.storage
            .movies()
            .create(&test_util::new_movie(
                self.next_provider_id(),
                title,
                self.movies,
            ))
            .await
            .expect("a movie")
    }

    async fn movie_file(&self, movie_id: i64) {
        self.storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                format!("/library/movies/{movie_id}.mkv"),
                1_024,
                QualityTier::BluRay1080p,
                at(2),
            ))
            .await
            .expect("a movie file");
    }

    async fn series(&self, title: &str) -> Series {
        self.storage
            .series()
            .create(&test_util::new_series(
                self.next_provider_id(),
                title,
                self.tv,
            ))
            .await
            .expect("a series")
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
                format!("/library/tv/{series_id}.mkv"),
                1_024,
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

    async fn artist(&self, name: &str) -> Artist {
        self.storage
            .artists()
            .create(&test_util::new_artist(
                name,
                self.music,
                SEEDED_METADATA_PROFILE,
            ))
            .await
            .expect("an artist")
    }

    async fn album(&self, artist: &Artist, title: &str) -> i64 {
        self.storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(1)),
                monitored: true,
            })
            .await
            .expect("an album")
            .id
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
            .insert(&test_util::track_file(
                track.id,
                format!("/library/music/{}.flac", track.id),
                1_024,
                None,
                None,
                at(2),
            ))
            .await
            .expect("a track file");
    }

    fn next_provider_id(&self) -> u32 {
        self.provider_ids.fetch_add(1, Ordering::Relaxed)
    }
}
