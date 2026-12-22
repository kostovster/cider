//! Finds a title of the library in Plex, over the one Plex client boot builds.

use std::cmp::Reverse;
use std::sync::Arc;

use async_trait::async_trait;
use cider_api::{PlexLinkError, PlexLinkView, PlexLinks, PlexTitle};
use cider_core::MediaType;
use cider_mediaserver::{HeldAlbum, HeldArtist, PlexClient, PlexError, PlexLookup};
use cider_storage::{Storage, StorageError};
use jiff::{SignedDuration, Timestamp};

/// How long Plex may take to scan a folder it was asked to refresh: until then
/// it can list a title as it was before.
pub const PLEX_SCAN_TIME: SignedDuration = SignedDuration::from_mins(10);

const ALBUMS_TRIED: usize = 5;

/// The titles `storage` holds, as `plex` lists them.
pub struct LibraryInPlex {
    storage: Storage,
    plex: Option<Arc<PlexClient>>,
}

impl LibraryInPlex {
    pub const fn new(storage: Storage, plex: Option<Arc<PlexClient>>) -> Self {
        Self { storage, plex }
    }

    async fn unlisted(
        &self,
        title: PlexTitle,
        now: Timestamp,
    ) -> Result<PlexLinkView, PlexLinkError> {
        let landed = self
            .storage
            .library_titles()
            .newest_landing(title.kind(), title.id())
            .await?;
        Ok(
            if landed.is_some_and(|landed| may_be_scanning(landed, now)) {
                PlexLinkView::NotListedYet
            } else {
                PlexLinkView::NotListed
            },
        )
    }

    async fn album(&self, plex: &PlexClient, id: i64) -> Result<PlexLookup, PlexLinkError> {
        match held_albums(&self.storage, &[id]).await?.first() {
            Some(album) => plex.find_album(album).await.map_err(|err| failure(&err)),
            None => Ok(PlexLookup::NotListed),
        }
    }

    async fn artist(&self, plex: &PlexClient, id: i64) -> Result<PlexLookup, PlexLinkError> {
        match self.held_artist(id).await? {
            Some(artist) => plex.find_artist(&artist).await.map_err(|err| failure(&err)),
            None => Ok(PlexLookup::NotListed),
        }
    }

    // The artist with the albums he has the most files of.
    async fn held_artist(&self, id: i64) -> Result<Option<HeldArtist>, StorageError> {
        let Some(artist) = self.storage.artists().by_id(id).await? else {
            return Ok(None);
        };
        let albums = self.storage.albums();
        let mut ids: Vec<i64> = albums
            .by_artist(id)
            .await?
            .into_iter()
            .map(|album| album.id)
            .collect();
        let files = albums.list_file_aggregates_for_albums(&ids).await?;
        ids.retain(|album| files.contains_key(album));
        ids.sort_by_key(|album| Reverse(files.get(album).map(|held| held.track_file_count)));
        ids.truncate(ALBUMS_TRIED);
        let albums = held_albums(&self.storage, &ids).await?;
        Ok(Some(HeldArtist::new(artist.name, albums)))
    }
}

#[async_trait]
impl PlexLinks for LibraryInPlex {
    async fn link(&self, title: PlexTitle) -> Result<PlexLinkView, PlexLinkError> {
        let Some(plex) = self.plex.as_deref() else {
            return Ok(PlexLinkView::NotConnected);
        };
        let found = match title {
            PlexTitle::Movie { tmdb_id, .. } => {
                plex.find_movie(tmdb_id).await.map_err(|err| failure(&err))
            }
            PlexTitle::Series { tvdb_id, .. } => {
                plex.find_series(tvdb_id).await.map_err(|err| failure(&err))
            }
            PlexTitle::Artist { id } => self.artist(plex, id).await,
            PlexTitle::Album { id } => self.album(plex, id).await,
        }?;
        match found {
            PlexLookup::NoLibrary => Ok(PlexLinkView::NotConnected),
            PlexLookup::NotListed => self.unlisted(title, Timestamp::now()).await,
            PlexLookup::Listed(link) => Ok(PlexLinkView::Listed {
                web_url: link.web_url(),
                app_url: link.app_url(),
            }),
        }
    }
}

fn may_be_scanning(landed: Timestamp, now: Timestamp) -> bool {
    now.duration_since(landed) < PLEX_SCAN_TIME
}

fn failure(err: &PlexError) -> PlexLinkError {
    PlexLinkError::Plex(err.plain_cause())
}

/// The albums with `ids` and the file of each of their tracks, in that order;
/// one deleted meanwhile is left out.
///
/// # Errors
/// The storage failure that kept them from being read.
pub async fn held_albums(storage: &Storage, ids: &[i64]) -> Result<Vec<HeldAlbum>, StorageError> {
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut titles = storage.albums().titles_for(ids).await?;
    let mut albums = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(album) = titles.remove(id) {
            let files = storage.track_files().own_file_paths(*id).await?;
            albums.push(HeldAlbum::new(album.title, album.artist, &files, &roots));
        }
    }
    Ok(albums)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::sync::Arc;
    use std::time::Duration;

    use cider_api::{PlexLinkError, PlexLinkView, PlexLinks as _, PlexTitle};
    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_core::{MediaType, QualityTier, ReleaseType, TmdbId, TvdbId};
    use cider_http::test_util;
    use cider_mediaserver::{PLEX_LOOKUP_DEADLINE, PlexClient, PlexConfig, PlexSections};
    use cider_storage::test_util::{self as store, Placement, TestStorage, at, storage};
    use cider_storage::{NewAlbum, NewEpisode, NewSeason, NewTrack, NewTrackFile, Storage};
    use cider_test_support::fault;
    use jiff::{SignedDuration, Timestamp};
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{LibraryInPlex, PLEX_SCAN_TIME, may_be_scanning};

    const TOKEN: &str = "plex-token-xyz";

    #[tokio::test]
    async fn without_a_plex_client_or_a_library_of_its_kind_a_title_is_not_connected() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        let movie = movie_603(1);

        let without_plex = LibraryInPlex::new(storage.clone(), None);
        let without_library = over(&storage, &server, PlexSections::default());

        assert_eq!(
            (PlexLinkView::NotConnected, PlexLinkView::NotConnected),
            (
                without_plex.link(movie).await.expect("nothing to fail"),
                without_library.link(movie).await.expect("nothing to fail"),
            ),
        );
        assert_eq!(Vec::<String>::new(), searched(&server).await);
    }

    #[tokio::test]
    async fn a_video_is_looked_for_in_the_library_of_its_kind() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        answers(
            &server,
            "/library/sections/1/all",
            &json!([{ "ratingKey": "101", "Guid": [{ "id": "tmdb://603" }] }]),
        )
        .await;
        answers(
            &server,
            "/library/sections/2/all",
            &json!([{ "ratingKey": "201", "Guid": [{ "id": "tvdb://603" }] }]),
        )
        .await;
        let links = over(&storage, &server, all_sections());

        assert_eq!(
            (listed("101"), listed("201")),
            (
                links.link(movie_603(1)).await.expect("found"),
                links.link(series_603(1)).await.expect("found"),
            ),
        );
    }

    #[tokio::test]
    async fn an_album_is_looked_for_by_the_files_the_library_records() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        let artist = artist(&storage).await;
        let album = album(&storage, artist, "Animals", 2, at(3)).await;
        found(&server, "Animals", &json!([{ "ratingKey": "401" }])).await;
        answers(
            &server,
            "/library/metadata/401/children",
            &json!([{ "Media": [{ "Part": [{ "file": "/Music/Animals/2.flac" }] }] }]),
        )
        .await;

        let found = over(&storage, &server, all_sections())
            .link(PlexTitle::Album { id: album })
            .await;

        assert_eq!(listed("401"), found.expect("found"));
    }

    #[tokio::test]
    async fn an_artist_is_looked_for_by_at_most_five_albums_the_fullest_first() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        let artist = artist(&storage).await;
        for (title, files) in [
            ("One", 1),
            ("Seven", 7),
            ("Two", 2),
            ("Nothing", 0),
            ("Six", 6),
            ("Three", 3),
            ("Five", 5),
            ("Four", 4),
        ] {
            album(&storage, artist, title, files, at(3)).await;
        }

        let found = over(&storage, &server, all_sections())
            .link(PlexTitle::Artist { id: artist })
            .await;

        assert_eq!(PlexLinkView::NotListed, found.expect("the lookup ends"));
        assert_eq!(
            vec!["Pink Floyd", "Seven", "Six", "Five", "Four", "Three"],
            searched(&server).await,
        );
    }

    #[tokio::test]
    async fn a_title_deleted_meanwhile_is_not_listed_and_asks_plex_nothing() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        let links = over(&storage, &server, all_sections());

        assert_eq!(
            (PlexLinkView::NotListed, PlexLinkView::NotListed),
            (
                links
                    .link(PlexTitle::Artist { id: 9 })
                    .await
                    .expect("no failure"),
                links
                    .link(PlexTitle::Album { id: 9 })
                    .await
                    .expect("no failure"),
            ),
        );
        assert_eq!(Vec::<String>::new(), searched(&server).await);
    }

    #[tokio::test]
    async fn a_title_plex_does_not_list_is_awaited_only_while_plex_may_scan_its_newest_file() {
        let minute = SignedDuration::from_mins(1);
        for (since, expected) in [
            (SignedDuration::ZERO, PlexLinkView::NotListedYet),
            (PLEX_SCAN_TIME - minute, PlexLinkView::NotListedYet),
            (PLEX_SCAN_TIME + minute, PlexLinkView::NotListed),
        ] {
            let TestStorage { storage, dir: _db } = storage().await;
            let server = plex().await;
            for section in ["1", "2"] {
                let listing = format!("/library/sections/{section}/all");
                answers(&server, &listing, &json!([])).await;
            }
            let landed = Timestamp::now() - since;
            let artist = artist(&storage).await;
            album(&storage, artist, "Meddle", 1, at(3)).await;
            let album = album(&storage, artist, "Animals", 1, landed).await;
            let links = over(&storage, &server, all_sections());

            for title in [
                movie_603(movie(&storage, landed).await),
                series_603(series(&storage, landed).await),
                PlexTitle::Artist { id: artist },
                PlexTitle::Album { id: album },
            ] {
                assert_eq!(
                    expected,
                    links.link(title).await.expect("the lookup ends"),
                    "{title:?}, landed {since} ago",
                );
            }
        }
    }

    #[test]
    fn a_scan_is_over_once_its_time_has_passed() {
        let landed = at(1_000);
        let second = SignedDuration::from_secs(1);

        assert_eq!(
            [true, false],
            [PLEX_SCAN_TIME - second, PLEX_SCAN_TIME]
                .map(|since| may_be_scanning(landed, landed + since)),
        );
    }

    #[tokio::test]
    async fn when_a_file_landed_is_read_only_for_a_title_plex_does_not_list() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = plex().await;
        let film = json!([{ "ratingKey": "101", "Guid": [{ "id": "tmdb://603" }] }]);
        answers(&server, "/library/sections/1/all", &film).await;
        answers(&server, "/library/sections/2/all", &json!([])).await;
        fault::drop_table(&storage, "movie_files").await;
        fault::drop_table(&storage, "episode_files").await;
        let links = over(&storage, &server, all_sections());

        assert_eq!(
            listed("101"),
            links.link(movie_603(1)).await.expect("nothing to read"),
        );
        let unread = links.link(series_603(1)).await;
        assert!(
            matches!(unread, Err(PlexLinkError::Storage(_))),
            "got {unread:?}",
        );
    }

    #[tokio::test]
    async fn a_plex_failure_names_neither_the_server_nor_the_token() {
        let TestStorage { storage, dir: _db } = storage().await;
        let server = MockServer::start().await;
        let address = server.address().to_string();
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(503).set_body_string(format!("{TOKEN} at {address}")),
            )
            .mount(&server)
            .await;
        let movie = movie_603(1);

        let failed = over(&storage, &server, all_sections()).link(movie).await;

        match failed {
            Err(PlexLinkError::Plex(cause)) => {
                assert_eq!("it answered 503 Service Unavailable", cause);
            }
            other => panic!("Plex failed: {other:?}"),
        }
    }

    // `REQUEST_TIMEOUT_SECS` in cider-api's `router.rs`, restated: the router keeps it private,
    // so the two have no compile-time link.
    #[test]
    fn a_lookup_ends_before_the_api_gives_a_request_up() {
        let api_request_timeout = Duration::from_secs(30);
        assert!(
            PLEX_LOOKUP_DEADLINE < api_request_timeout,
            "{PLEX_LOOKUP_DEADLINE:?} must stay under {api_request_timeout:?}",
        );
    }

    fn movie_603(id: i64) -> PlexTitle {
        let tmdb_id = TmdbId::try_from(603_u32).expect("a TMDB id");
        PlexTitle::Movie { id, tmdb_id }
    }

    fn series_603(id: i64) -> PlexTitle {
        let tvdb_id = TvdbId::try_from(603_u32).expect("a TVDB id");
        PlexTitle::Series { id, tvdb_id }
    }

    fn listed(key: &str) -> PlexLinkView {
        PlexLinkView::Listed {
            web_url: format!(
                "https://app.plex.tv/desktop/#!/server/abc123/details?key=%2Flibrary%2Fmetadata%2F{key}"
            ),
            app_url: format!(
                "plex://preplay/?metadataKey=%2Flibrary%2Fmetadata%2F{key}&server=abc123"
            ),
        }
    }

    fn all_sections() -> PlexSections {
        PlexSections {
            movies: Some("1".to_owned()),
            series: Some("2".to_owned()),
            music: Some("7".to_owned()),
        }
    }

    fn over(storage: &Storage, server: &MockServer, sections: PlexSections) -> LibraryInPlex {
        let client = PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new(TOKEN),
                sections,
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("plex client builds");
        LibraryInPlex::new(storage.clone(), Some(Arc::new(client)))
    }

    // A Plex whose searches find nothing but what a test mounts before them.
    async fn plex() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "machineIdentifier": "abc123" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Directory": [
                    { "key": "7", "type": "artist", "Location": [{ "path": "/Music" }] }
                ] }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections/7/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "MediaContainer": {} })))
            .with_priority(9)
            .mount(&server)
            .await;
        server
    }

    async fn answers(server: &MockServer, at: &str, rows: &Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "MediaContainer": { "Metadata": rows } })),
            )
            .mount(server)
            .await;
    }

    async fn found(server: &MockServer, title: &str, rows: &Value) {
        Mock::given(method("GET"))
            .and(path("/library/sections/7/search"))
            .and(query_param("title", title))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "MediaContainer": { "Metadata": rows } })),
            )
            .mount(server)
            .await;
    }

    async fn searched(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _)| name == "title")
                    .map(|(_, title)| title.into_owned())
            })
            .collect()
    }

    async fn movie(storage: &Storage, landed: Timestamp) -> i64 {
        let movies = Placement::on_seeded_profile(storage, MediaType::Movies, "/movies").await;
        let movie = storage
            .movies()
            .create(&store::new_movie(603, "The Matrix", movies))
            .await
            .expect("movie")
            .id;
        storage
            .movie_files()
            .insert(&store::movie_file(
                movie,
                "/movies/1.mkv".to_owned(),
                1,
                QualityTier::BluRay1080p,
                landed,
            ))
            .await
            .expect("the file is recorded");
        movie
    }

    async fn series(storage: &Storage, landed: Timestamp) -> i64 {
        let tv = Placement::on_seeded_profile(storage, MediaType::Tv, "/tv").await;
        let series_id = storage
            .series()
            .create(&store::new_series(603, "Orbit", tv))
            .await
            .expect("series")
            .id;
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let episode = storage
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
            .expect("episode");
        let file = storage
            .episode_files()
            .create(&store::episode_file(
                "/tv/1.mkv".to_owned(),
                1,
                None,
                None,
                landed,
            ))
            .await
            .expect("the file is recorded");
        storage
            .episode_files()
            .attach(file.id, &[episode.id])
            .await
            .expect("the file backs its episode");
        series_id
    }

    async fn artist(storage: &Storage) -> i64 {
        let music = Placement::on_seeded_profile(storage, MediaType::Music, "/music").await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")[0]
            .id;
        storage
            .artists()
            .create(&store::new_artist("Pink Floyd", music, metadata))
            .await
            .expect("artist")
            .id
    }

    async fn album(
        storage: &Storage,
        artist_id: i64,
        title: &str,
        files: u16,
        landed: Timestamp,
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
            .expect("album")
            .id;
        for number in 1..=files {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: None,
                })
                .await
                .expect("track")
                .id;
            storage
                .track_files()
                .insert(&NewTrackFile {
                    track_id: track,
                    path: format!("/music/{title}/{number}.flac"),
                    size_bytes: 1,
                    quality: Some(QualityTier::Flac),
                    parsed: None,
                    imported_at: landed,
                    grab_id: None,
                })
                .await
                .expect("the file is recorded");
        }
        album
    }
}
