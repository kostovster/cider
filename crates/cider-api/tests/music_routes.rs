// The metadata-profile routes run against REAL storage (so the seeded profiles + the FK RESTRICT are exercised, since those policies live in the handler / migration, not the fake).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#![allow(clippy::similar_names)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cider_api::music_routes::port::{
    AlbumAddition, AlbumDetail, AlbumRefresh, ArtistDetail, ArtistLibrary, ManualImportDownload,
};
use cider_api::music_routes::test_fake::FakeArtistLibrary;
use cider_api::test_util::{bearer, drop_once_gone, json_request, seed_admin_key};
use cider_api::{ClientQueue, EventHub, RouterDeps, ServerEvent, build_router};
use cider_common::rfc3339;
use cider_core::{
    Album, AlbumCredit, AlbumGenres, AlbumMetadataSearchResult, Artist, ArtistMetadataSearchResult,
    CreditedArtist, EditionExtra, Genre, GenreSource, GrabTargetKind, MbId, MediaType, QualityTier,
    ReleaseProtocol, ReleaseType, Track, TrackHistory,
};
use cider_import::music::{DownloadFile, FileMapping, FoundBy, MappedOutcome, Placement};
use cider_import::{AlbumRescanSummary, ImportError, RefusalReason};
use cider_search::{
    IndexerFailureView, QueueItemView, QueueStateView, ReleaseOrigin, ReleaseView,
    ReleaseViewParts, ScoreView,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    AlbumCounts, AlbumFileAggregate, AlbumTrackFacets, FileNote, GrabTarget, HistoryLine, NewAlbum,
    NewGrab, NewTrack, Storage,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::Receiver;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use axum::http::StatusCode;

struct Harness {
    router: axum::Router,
    key: String,
    storage: Storage,
    hub: EventHub,
    _dir: TempDir,
}

fn mb_id() -> MbId {
    MbId::try_from("83d91898-7763-47d7-b03b-b92132375c47").expect("mbid")
}

fn artist(id: i64) -> Artist {
    Artist {
        id,
        mb_id: Some(mb_id()),
        name: "Pink Floyd".to_owned(),
        sort_name: "Pink Floyd".to_owned(),
        country: Some("GB".to_owned()),
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 2,
        root_folder_id: 3,
        path: None,
        added_at: at(1_000),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    }
}

// Enough for the artist-image rule, which reads only the artist and its album-cover fallback.
fn bare_detail(artist: Artist) -> ArtistDetail {
    ArtistDetail {
        artist,
        albums: Vec::new(),
        history: Vec::new(),
        album_facets: HashMap::new(),
        studio_albums_lacking: 0,
    }
}

fn album(id: i64, artist_id: i64, release_type: ReleaseType, monitored: bool) -> Album {
    Album {
        id,
        artist_id,
        mb_id: None,
        title: "Animals".to_owned(),
        release_type,
        released_at: None,
        monitored,
        cover_art_url: None,
    }
}

// The facets of an album with no optional track.
fn facets(total: u32, have: u32) -> AlbumTrackFacets {
    AlbumTrackFacets {
        total,
        have,
        missing: total - have,
    }
}

fn release(id: &str, score: i32) -> ReleaseView {
    ReleaseView::from_parts(ReleaseViewParts {
        release_id: id.to_owned(),
        title: format!("Pink.Floyd.Animals.{id}"),
        download_url: format!("magnet:?xt=urn:btih:{id}"),
        protocol: ReleaseProtocol::Torrent,
        size_bytes: 1_000,
        seeders: Some(10),
        leechers: Some(1),
        quality: QualityTier::Flac,
        published_at: 2_000,
        categories: vec![3040],
        served_by: "idx".to_owned(),
        indexers: vec!["idx".to_owned()],
        score: ScoreView {
            total: score,
            components: BTreeMap::new(),
        },
        source_signals: None,
        expected_audio_count: None,
        blocklisted: false,
    })
}

// With real storage (so the seeded metadata profiles are present).
async fn harness(library: Arc<FakeArtistLibrary>) -> Harness {
    harness_inner(Some(library)).await
}

async fn harness_disabled() -> Harness {
    harness_inner(None).await
}

async fn harness_inner(library: Option<Arc<FakeArtistLibrary>>) -> Harness {
    let TestStorage { storage, dir } = storage().await;
    let key = seed_admin_key(&storage).await;
    let artists: Option<Arc<dyn ArtistLibrary>> = library.map(|c| {
        let library: Arc<dyn ArtistLibrary> = c;
        library
    });
    let hub = EventHub::new();
    let (router, _token) = build_router(RouterDeps {
        events: hub.clone(),
        artists,
        ..RouterDeps::for_tests(storage.clone())
    });
    Harness {
        router,
        key,
        storage,
        hub,
        _dir: dir,
    }
}

impl Harness {
    async fn send(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        cider_api::test_util::send(&self.router, method, uri, &[bearer(&self.key)], body).await
    }

    async fn close(self) {
        self.storage.close().await;
    }
}

#[tokio::test]
async fn lookup_resolves_to_the_literal_route_not_the_id_route() {
    // `GET /api/artists/lookup?query=` must hit the lookup handler (200 with
    // candidates), NOT the `/{id}` route (which would 400 on the non-numeric id
    // or 404). The candidate's mb_id proves the lookup ran.
    let library =
        Arc::new(
            FakeArtistLibrary::default().seed_candidates(vec![ArtistMetadataSearchResult {
                mb_id: mb_id(),
                name: "Pink Floyd".to_owned(),
                sort_name: Some("Pink Floyd".to_owned()),
                disambiguation: None,
                country: Some("GB".to_owned()),
            }]),
        );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists/lookup?query=floyd", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        "83d91898-7763-47d7-b03b-b92132375c47",
        body[0]["mb_id"].as_str().expect("mb_id"),
    );
    h.close().await;
}

#[tokio::test]
async fn album_lookup_returns_candidates_with_artist_credit_and_cover_art() {
    // `GET /api/albums/lookup?query=` resolves to the literal lookup route (not
    // `/{id}`) and projects each release-group candidate with its parent-artist
    // credit and the derived Cover Art Archive URL. A candidate crediting
    // several artists offers its first; a creditless candidate keeps null
    // artist fields rather than being dropped.
    let library = Arc::new(FakeArtistLibrary::default().seed_album_candidates(vec![
        AlbumMetadataSearchResult {
            mb_id: MbId::try_from("b1392450-e666-3926-a536-22c65f834433").expect("rg mbid"),
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            year: Some(1997),
            credit: AlbumCredit::new(
                "Pink Floyd & Radiohead".to_owned(),
                vec![
                    CreditedArtist {
                        mb_id: mb_id(),
                        name: "Pink Floyd".to_owned(),
                    },
                    CreditedArtist {
                        mb_id: MbId::try_from("a74b1b7f-71a5-4011-9441-d0b5e4122711")
                            .expect("artist mbid"),
                        name: "Radiohead".to_owned(),
                    },
                ],
            ),
        },
        AlbumMetadataSearchResult {
            mb_id: MbId::try_from("1b022e01-4da6-387b-8658-8678046e4cef").expect("rg mbid"),
            title: "Creditless".to_owned(),
            release_type: ReleaseType::Compilation,
            year: None,
            credit: None,
        },
    ]));
    let h = harness(library).await;
    let (status, body) = h
        .send("GET", "/api/albums/lookup?query=computer", None)
        .await;
    assert_eq!(StatusCode::OK, status);
    let rows = body.as_array().expect("array");
    assert_eq!(2, rows.len());
    assert_eq!(
        "b1392450-e666-3926-a536-22c65f834433",
        rows[0]["mb_id"].as_str().expect("mb_id"),
    );
    assert_eq!("Album", rows[0]["release_type"].as_str().expect("type"));
    assert_eq!(1997, rows[0]["year"].as_u64().expect("year"));
    assert_eq!(
        "83d91898-7763-47d7-b03b-b92132375c47",
        rows[0]["artist_mb_id"].as_str().expect("artist mbid"),
    );
    assert_eq!(
        "Pink Floyd",
        rows[0]["artist_name"].as_str().expect("artist name"),
    );
    assert_eq!(
        "https://coverartarchive.org/release-group/b1392450-e666-3926-a536-22c65f834433/front-500",
        rows[0]["cover_art_url"].as_str().expect("cover art"),
    );
    assert!(rows[1]["artist_mb_id"].is_null());
    assert!(rows[1]["artist_name"].is_null());
    h.close().await;
}

#[tokio::test]
async fn a_lookup_names_the_artist_the_library_has() {
    let candidates = [mb_id(), mbid(OTHER_ARTIST_MB)]
        .map(|mb_id| ArtistMetadataSearchResult {
            mb_id,
            name: "Pink Floyd".to_owned(),
            sort_name: None,
            disambiguation: None,
            country: None,
        })
        .to_vec();
    let h = harness(Arc::new(
        FakeArtistLibrary::default().seed_candidates(candidates),
    ))
    .await;
    let artist_id = seed_two_album_library(&h.storage).await;

    let (_, body) = h.send("GET", "/api/artists/lookup?query=floyd", None).await;

    assert_eq!(
        (json!({ "id": artist_id, "held": true }), Value::Null),
        (body[0]["library"].clone(), body[1]["library"].clone()),
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_only_listed_is_not_named() {
    let released = |mb: &str| AlbumMetadataSearchResult {
        mb_id: mbid(mb),
        title: "Animals".to_owned(),
        release_type: ReleaseType::Album,
        year: None,
        credit: None,
    };
    let library = FakeArtistLibrary::default().seed_album_candidates(vec![
        released(MONITORED_MB),
        released(LISTED_MB),
        released(UNKNOWN_MB),
    ]);
    let h = harness(Arc::new(library)).await;
    let artist_id = seed_music_artist(&h.storage).await;
    let monitored = seed_album(&h.storage, artist_id, MONITORED_MB, true).await;
    let listed = seed_album(&h.storage, artist_id, LISTED_MB, false).await;
    let lookup = async || {
        let (_, body) = h
            .send("GET", "/api/albums/lookup?query=animals", None)
            .await;
        [0, 1, 2].map(|row: usize| body[row]["library"].clone())
    };

    let before = lookup().await;
    seed_track_with_file(&h.storage, listed).await;

    assert_eq!(
        (
            [
                json!({ "id": monitored, "held": false }),
                Value::Null,
                Value::Null,
            ],
            [
                json!({ "id": monitored, "held": false }),
                json!({ "id": listed, "held": true }),
                Value::Null,
            ],
        ),
        (before, lookup().await),
        "an unmonitored album is named once something of it is on disk",
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_candidate_names_the_librarys_artist() {
    let credited = |mb: &str, artists: &[&str]| AlbumMetadataSearchResult {
        mb_id: mbid(mb),
        title: "Animals".to_owned(),
        release_type: ReleaseType::Album,
        year: None,
        credit: AlbumCredit::new(
            "Several".to_owned(),
            artists
                .iter()
                .map(|artist| CreditedArtist {
                    mb_id: mbid(artist),
                    name: "One of them".to_owned(),
                })
                .collect(),
        ),
    };
    let floyd = mb_id();
    let library = FakeArtistLibrary::default().seed_album_candidates(vec![
        credited(UNKNOWN_MB, &[UNKNOWN_ARTIST_MB, floyd.as_str()]),
        credited(LISTED_MB, &[OTHER_ARTIST_MB, floyd.as_str()]),
        credited(MONITORED_MB, &[UNKNOWN_ARTIST_MB]),
    ]);
    let h = harness(Arc::new(library)).await;
    let floyd = seed_music_artist(&h.storage).await;
    let placed = h
        .storage
        .artists()
        .by_id(floyd)
        .await
        .expect("a read")
        .expect("the artist");
    h.storage
        .artists()
        .create(&cider_storage::NewArtist {
            mb_id: Some(mbid(OTHER_ARTIST_MB)),
            name: "Radiohead".to_owned(),
            sort_name: "Radiohead".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: placed.metadata_profile_id,
            quality_profile_id: placed.quality_profile_id,
            root_folder_id: placed.root_folder_id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("another artist");
    seed_album(&h.storage, floyd, LISTED_MB, false).await;

    let (_, body) = h
        .send("GET", "/api/albums/lookup?query=animals", None)
        .await;

    assert_eq!(
        [json!(floyd), json!(floyd), Value::Null],
        [0, 1, 2].map(|row: usize| body[row]["artist_id"].clone()),
        "a later credit counts, and the artist that has the album goes before an earlier credit",
    );
    h.close().await;
}

const OTHER_ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const UNKNOWN_ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-000000000001";
const MONITORED_MB: &str = "b1392450-e666-3926-a536-000000000001";
const LISTED_MB: &str = "b1392450-e666-3926-a536-000000000002";
const UNKNOWN_MB: &str = "b1392450-e666-3926-a536-000000000003";

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("mbid")
}

async fn seed_album(storage: &Storage, artist_id: i64, mb: &str, monitored: bool) -> i64 {
    storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(mbid(mb)),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored,
        })
        .await
        .expect("an album")
        .id
}

async fn seed_track_with_file(storage: &Storage, album_id: i64) {
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Dogs".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("a track");
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track.id,
            format!("/music/{}.flac", track.id),
            1_024,
            None,
            None,
            at(2),
        ))
        .await
        .expect("a track file");
}

#[tokio::test]
async fn get_artist_returns_detail_with_discography_and_history() {
    let detail = ArtistDetail {
        artist: artist(1),
        albums: vec![
            album(5, 1, ReleaseType::Album, true),
            album(6, 1, ReleaseType::Single, false),
        ],
        history: vec![HistoryLine {
            album_id: 5,
            kind: cider_core::TrackHistoryKind::Imported,
            release_title: None,
            note: None,
            track_count: 10,
            at: at(30),
        }],
        // Album 5 is complete (10/10); album 6 is partial (1/3).
        album_facets: HashMap::from([(5, facets(10, 10)), (6, facets(3, 1))]),
        studio_albums_lacking: 0,
    };
    let library = Arc::new(FakeArtistLibrary::default().seed_detail(detail));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists/1", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Pink Floyd", body["artist"]["name"].as_str().expect("name"));
    assert_eq!("GB", body["country"].as_str().expect("country"));
    let albums = body["albums"].as_array().expect("albums");
    assert_eq!(2, albums.len());
    let album_by_id = |id: i64| {
        albums
            .iter()
            .find(|a| a["id"].as_i64() == Some(id))
            .unwrap_or_else(|| panic!("album {id} in the detail"))
    };
    assert_eq!(
        10,
        album_by_id(5)["track_count"].as_u64().expect("track_count")
    );
    assert_eq!(
        10,
        album_by_id(5)["have_track_count"]
            .as_u64()
            .expect("have_track_count"),
    );
    assert_eq!(
        3,
        album_by_id(6)["track_count"].as_u64().expect("track_count")
    );
    assert_eq!(
        1,
        album_by_id(6)["have_track_count"].as_u64().expect("have")
    );
    assert_eq!(13, body["track_total"].as_u64().expect("track_total"));
    assert_eq!(
        1,
        body["complete_album_count"]
            .as_u64()
            .expect("complete_album_count"),
        "only the fully-filed album counts as complete",
    );
    assert_eq!(
        json!([{
            "album_id": 5,
            "event": "imported",
            "release_title": null,
            "note": null,
            "track_count": 10,
            "at": rfc3339::print(at(30)),
        }]),
        body["history"],
        "a History line names its album and counts its tracks",
    );
    // The unified library state is served on the artist (a rollup of
    // its monitored albums) and on every discography album. Album 5 is fully
    // filed → available; album 6 is a released, partly-filed album → missing.
    let valid = ["downloading", "missing", "upcoming", "available"];
    let artist_state = body["artist"]["state"]
        .as_str()
        .expect("the artist detail view carries a library state");
    assert!(
        valid.contains(&artist_state),
        "artist state: {artist_state}"
    );
    assert_eq!(
        "available",
        album_by_id(5)["state"].as_str().expect("album 5 state"),
    );
    assert_eq!(
        "missing",
        album_by_id(6)["state"].as_str().expect("album 6 state"),
    );
    h.close().await;
}

#[tokio::test]
async fn get_artist_names_a_line_of_vanished_files_file_vanished() {
    let mut detail = bare_detail(artist(1));
    detail.history = vec![HistoryLine {
        album_id: 6,
        kind: cider_core::TrackHistoryKind::Deleted,
        release_title: None,
        note: Some(FileNote::Vanished),
        track_count: 2,
        at: at(20),
    }];
    let h = harness(Arc::new(FakeArtistLibrary::default().seed_detail(detail))).await;
    let (status, body) = h.send("GET", "/api/artists/1", None).await;
    assert_eq!(
        (
            StatusCode::OK,
            json!([{
                "album_id": 6,
                "event": "deleted",
                "release_title": null,
                "note": "file_vanished",
                "track_count": 2,
                "at": rfc3339::print(at(20)),
            }])
        ),
        (status, body["history"].clone()),
        "a line of files gone outside cider serves its note as file_vanished",
    );
    h.close().await;
}

#[tokio::test]
async fn get_unknown_artist_is_404() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, _body) = h.send("GET", "/api/artists/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn get_artist_detail_carries_album_counts_from_the_discography() {
    let detail = ArtistDetail {
        artist: artist(1),
        albums: vec![
            album(5, 1, ReleaseType::Album, true),
            album(6, 1, ReleaseType::Single, false),
        ],
        history: vec![],
        album_facets: HashMap::from([(5, facets(10, 10)), (6, facets(3, 1))]),
        studio_albums_lacking: 0,
    };
    let library = Arc::new(FakeArtistLibrary::default().seed_detail(detail));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists/1", None).await;
    let artist = &body["artist"];
    assert_eq!(
        (StatusCode::OK, json!([2, 1, 2, 1, []])),
        (
            status,
            json!([
                artist["album_count"],
                artist["monitored_album_count"],
                artist["held_album_count"],
                artist["complete_album_count"],
                artist["missing_albums"],
            ]),
        ),
        "both albums are held and one whole; the other is not monitored, so none is missing",
    );
    h.close().await;
}

fn track(id: i64, album_id: i64, disc: u16, number: u16, title: &str) -> Track {
    Track {
        id,
        album_id,
        mb_id: None,
        disc_number: disc,
        track_number: number,
        title: title.to_owned(),
        duration_ms: Some(240_000),
    }
}

// The detail of album 5, "Animals" by artist 1: two tracks, only track 10 backed by a file.
fn animals_detail() -> AlbumDetail {
    AlbumDetail {
        album: album(5, 1, ReleaseType::Album, true),
        facets: facets(2, 1),
        artist_id: 1,
        artist_name: "Pink Floyd".to_owned(),
        genres: Some(AlbumGenres {
            genres: ["progressive rock", "uk garage"]
                .map(|name| Genre::listed(name).expect("a genre"))
                .to_vec(),
            source: GenreSource::MusicBrainz,
        }),
        tracks: vec![
            track(10, 5, 1, 1, "Pigs on the Wing"),
            track(11, 5, 1, 2, "Dogs"),
        ],
        tracks_with_files: HashSet::from([10]),
        edition_extras: HashMap::new(),
        files: AlbumFileAggregate {
            track_file_count: 1,
            total_size_bytes: 41_000_000,
            latest_imported_at: Some(at(3_000)),
            dominant_quality: Some(QualityTier::Flac),
        },
        history: vec![HistoryLine {
            album_id: 5,
            kind: cider_core::TrackHistoryKind::Failed,
            release_title: None,
            note: Some(FileNote::ImportConflict),
            track_count: 1,
            at: at(30),
        }],
    }
}

#[tokio::test]
async fn get_album_returns_detail_with_tracks_files_history_and_artist() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album_detail(animals_detail()));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/albums/5", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Animals", body["album"]["title"].as_str().expect("title"));
    assert_eq!(1, body["artist_id"].as_i64().expect("artist_id"));
    assert_eq!(
        "Pink Floyd",
        body["artist_name"].as_str().expect("artist_name"),
    );
    assert_eq!(
        json!(["Progressive Rock", "UK Garage"]),
        body["genres"],
        "the genres as a page shows them",
    );
    assert_eq!(
        2,
        body["album"]["track_count"].as_u64().expect("track_count"),
        "the album view carries the album's track facets",
    );
    assert_eq!(1, body["album"]["have_track_count"].as_u64().expect("have"),);
    let tracks = body["tracks"].as_array().expect("tracks");
    assert_eq!(2, tracks.len());
    let track_by_number = |number: u64| {
        tracks
            .iter()
            .find(|t| t["number"].as_u64() == Some(number))
            .unwrap_or_else(|| panic!("track {number} in the detail"))
    };
    assert!(
        track_by_number(1)["has_file"].as_bool().expect("has_file"),
        "the backed track reports a file",
    );
    assert!(
        !track_by_number(2)["has_file"].as_bool().expect("has_file"),
        "the fileless track reports no file",
    );
    // The track row's primary key rides on the wire as the canonical join key the
    // UI pairs a track to its file(s) on (seeded ids 10 and 11).
    assert_eq!(
        10,
        track_by_number(1)["id"].as_i64().expect("track id"),
        "the first track carries its seeded primary key",
    );
    assert_eq!(11, track_by_number(2)["id"].as_i64().expect("track id"),);
    // The unified library state is served on the album (a released, partly
    // filed album → missing) and on every track (file → available; file-less,
    // album not downloading → missing).
    assert_eq!(
        "missing",
        body["album"]["state"].as_str().expect("album state"),
    );
    assert_eq!(
        "available",
        track_by_number(1)["state"]
            .as_str()
            .expect("filed track state"),
    );
    assert_eq!(
        "missing",
        track_by_number(2)["state"]
            .as_str()
            .expect("file-less track state"),
    );
    assert_eq!(
        1,
        body["files"]["track_file_count"]
            .as_u64()
            .expect("track_file_count"),
    );
    assert_eq!("Flac", body["files"]["quality"].as_str().expect("quality"));
    assert_eq!(
        41_000_000,
        body["files"]["total_size_bytes"]
            .as_u64()
            .expect("total_size_bytes"),
    );
    assert!(
        body["files"]["latest_imported_at"].is_string(),
        "the latest import time is an RFC3339 string",
    );
    assert_eq!(
        json!([{
            "album_id": 5,
            "event": "failed",
            "release_title": null,
            "note": "import_conflict",
            "track_count": 1,
            "at": rfc3339::print(at(30)),
        }]),
        body["history"],
        "the album's History is its lines, each counting its tracks",
    );
    h.close().await;
}

#[tokio::test]
async fn get_unknown_album_is_404() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, _body) = h.send("GET", "/api/albums/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn an_album_delete_keeps_its_files_unless_asked() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(Arc::clone(&library)).await;

    let (omitted_status, _body) = h.send("DELETE", "/api/albums/5", None).await;
    let omitted = library.last_delete_album();
    let (asked_status, _body) = h
        .send("DELETE", "/api/albums/6?delete_files=true", None)
        .await;
    let asked = library.last_delete_album();

    assert_eq!(
        (
            (StatusCode::NO_CONTENT, Some((5, false))),
            (StatusCode::NO_CONTENT, Some((6, true))),
        ),
        ((omitted_status, omitted), (asked_status, asked)),
        "without delete_files the files stay; delete_files=true removes them",
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_delete_naming_the_camel_case_flag_is_a_400_that_deletes_nothing() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h
        .send("DELETE", "/api/albums/5?deleteFiles=false", None)
        .await;

    assert_eq!(
        (
            StatusCode::BAD_REQUEST,
            json!({"code": "bad_request", "message": "invalid query parameters"}),
            None,
        ),
        (status, body, library.last_delete_album()),
        "a key the delete does not take is refused in the error envelope before the port runs",
    );
    h.close().await;
}

#[tokio::test]
async fn delete_album_unknown_is_404() {
    let library =
        Arc::new(FakeArtistLibrary::default().seed_error(ImportError::AlbumNotFound { id: 999 }));
    let h = harness(library).await;
    let (status, _body) = h.send("DELETE", "/api/albums/999", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn delete_album_music_disabled_is_503() {
    let h = harness_disabled().await;
    let (status, _body) = h.send("DELETE", "/api/albums/5", None).await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn artists_list_music_disabled_names_the_setting() {
    const MUSIC_DISABLED: &str =
        "music library disabled: set a MusicBrainz contact email in Settings → Media servers";
    let h = harness_disabled().await;
    let (status, body) = h.send("GET", "/api/artists", None).await;
    assert_eq!(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "code": "unavailable", "message": MUSIC_DISABLED }),
        ),
        (status, body),
        "the 503 names the setting that enables the music library",
    );
    h.close().await;
}

#[tokio::test]
async fn refresh_album_returns_200_with_summary() {
    let library = Arc::new(FakeArtistLibrary::default().seed_refresh(AlbumRefresh {
        rescan: AlbumRescanSummary {
            pruned: 2,
            added: 1,
            ignored: 3,
            removed: 4,
        },
        tidied: 12,
    }));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h.send("POST", "/api/albums/5/refresh", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(2, body["pruned"].as_u64().expect("pruned"));
    assert_eq!(1, body["added"].as_u64().expect("added"));
    assert_eq!(3, body["ignored"].as_u64().expect("ignored"));
    assert_eq!(4, body["removed"].as_u64().expect("removed"));
    assert_eq!(12, body["tidied"].as_u64().expect("tidied"));
    assert_eq!(
        Some(5),
        library.last_refresh_album(),
        "the album id is forwarded to the library",
    );
    h.close().await;
}

#[tokio::test]
async fn refresh_album_music_disabled_is_503() {
    let h = harness_disabled().await;
    let (status, _body) = h.send("POST", "/api/albums/5/refresh", None).await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn refresh_album_folder_missing_is_409() {
    let library = Arc::new(FakeArtistLibrary::default().seed_error(
        ImportError::AlbumFolderMissing {
            album_id: 5,
            path: "/music/Artist/Album (2001)".to_owned(),
        },
    ));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h.send("POST", "/api/albums/5/refresh", None).await;
    assert_eq!(StatusCode::CONFLICT, status);
    let message = body["message"].as_str().expect("message");
    assert!(
        !message.contains('/'),
        "the client message must not leak a filesystem path: {message}",
    );
    assert!(
        message.contains("album") && message.contains('5'),
        "the client message stays meaningful (names the album and its id): {message}",
    );
    h.close().await;
}

async fn seed_music_artist(storage: &Storage) -> i64 {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let quality = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: music_quality_profile(),
            created_at: at(1),
        })
        .await
        .expect("quality");
    storage
        .artists()
        .create(&cider_storage::NewArtist {
            mb_id: Some(mb_id()),
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: 1,
            quality_profile_id: quality.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist")
        .id
}

// Seeds Pink Floyd with "Animals" (two tracks, one backed by a Flac file) and a bare "The Wall" (no tracks), returning the artist id.
async fn seed_two_album_library(storage: &cider_storage::Storage) -> i64 {
    let artist_id = seed_music_artist(storage).await;
    let animals = storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("animals")
        .id;
    storage
        .albums()
        .create(&cider_storage::NewAlbum {
            artist_id,
            mb_id: None,
            title: "The Wall".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("the wall");
    let t1 = storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: animals,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Pigs on the Wing".to_owned(),
            duration_ms: Some(85_000),
        })
        .await
        .expect("t1")
        .id;
    storage
        .tracks()
        .create(&cider_storage::NewTrack {
            album_id: animals,
            mb_id: None,
            disc_number: 1,
            track_number: 2,
            title: "Dogs".to_owned(),
            duration_ms: Some(1_020_000),
        })
        .await
        .expect("t2");
    storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            t1,
            "/music/animals-1.flac".to_owned(),
            41_000_000,
            Some(QualityTier::Flac),
            None,
            at(3_000),
        ))
        .await
        .expect("file");
    artist_id
}

fn album_by_title<'a>(albums: &'a [serde_json::Value], title: &str) -> &'a serde_json::Value {
    albums
        .iter()
        .find(|a| a["title"].as_str() == Some(title))
        .unwrap_or_else(|| panic!("album {title} in the list"))
}

#[tokio::test]
async fn artist_list_and_detail_show_the_same_fallback_cover() {
    const COVER: &str = "https://coverartarchive.org/release-group/newest/front-500";
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_detail(bare_detail(artist(1)))
            .seed_album_cover(1, COVER),
    );
    let h = harness(library).await;
    let (status, list) = h.send("GET", "/api/artists", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        Some(COVER),
        list[0]["image_url"].as_str(),
        "the grid shows the newest album cover for a portrait-less artist",
    );
    let (status, detail) = h.send("GET", "/api/artists/1", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        Some(COVER),
        detail["image_url"].as_str(),
        "the artist page shows the image the list shows",
    );
    assert_eq!(
        Some(COVER),
        detail["artist"]["image_url"].as_str(),
        "the nested artist view carries the same image",
    );
    h.close().await;
}

#[tokio::test]
async fn artist_detail_prefers_the_portrait_over_the_fallback_cover() {
    const PORTRAIT: &str = "https://commons.wikimedia.org/wiki/Special:FilePath/Pink_Floyd.jpg";
    let mut portrayed = artist(1);
    portrayed.image_url = Some(PORTRAIT.to_owned());
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_detail(bare_detail(portrayed))
            .seed_album_cover(
                1,
                "https://coverartarchive.org/release-group/newest/front-500",
            ),
    );
    let h = harness(library).await;
    let (status, detail) = h.send("GET", "/api/artists/1", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(Some(PORTRAIT), detail["image_url"].as_str());
    assert_eq!(Some(PORTRAIT), detail["artist"]["image_url"].as_str());
    h.close().await;
}

#[tokio::test]
async fn list_albums_returns_every_album_with_artist_counts_and_quality() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artist_id = seed_two_album_library(&h.storage).await;

    let (status, body) = h.send("GET", "/api/albums", None).await;
    assert_eq!(StatusCode::OK, status);
    let albums = body.as_array().expect("albums");
    assert_eq!(2, albums.len());
    let animals_view = album_by_title(albums, "Animals");
    assert_eq!(
        "Pink Floyd",
        animals_view["artist_name"].as_str().expect("artist_name"),
    );
    assert_eq!(
        artist_id,
        animals_view["artist_id"].as_i64().expect("artist_id"),
    );
    assert_eq!(
        2,
        animals_view["track_count"].as_u64().expect("track_count")
    );
    assert_eq!(1, animals_view["have_track_count"].as_u64().expect("have"),);
    assert_eq!("Flac", animals_view["quality"].as_str().expect("quality"));
    let wall_view = album_by_title(albums, "The Wall");
    assert_eq!(0, wall_view["track_count"].as_u64().expect("track_count"));
    assert!(
        wall_view["quality"].is_null(),
        "an album with no classified files has null quality",
    );
    h.close().await;
}

#[tokio::test]
async fn list_albums_carries_each_albums_last_search_and_outcome() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    seed_two_album_library(&h.storage).await;
    let (_, before) = h.send("GET", "/api/albums", None).await;
    let animals = album_by_title(before.as_array().expect("albums"), "Animals")["id"]
        .as_i64()
        .expect("id");
    h.storage
        .albums()
        .mark_searched(animals, at(5_000))
        .await
        .expect("stamp");
    h.storage
        .activity_events()
        .record_search_outcome(
            ActivitySubject::Album(animals),
            &TargetSearchOutcome::NoResults.into(),
            at(4_000),
        )
        .await
        .expect("outcome");

    let (status, body) = h.send("GET", "/api/albums", None).await;

    assert_eq!(StatusCode::OK, status, "the album list answers");
    let albums = body.as_array().expect("albums");
    let searched = |title: &str| {
        let album = album_by_title(albums, title);
        (
            album.get("last_search_at").cloned(),
            album.get("last_outcome").cloned(),
        )
    };
    assert_eq!(
        (
            (
                Some(json!(rfc3339::print(at(5_000)))),
                Some(json!({
                    "since": rfc3339::print(at(4_000)),
                    "season_pack": false,
                    "result": {"reason": "no_results"},
                })),
            ),
            (Some(Value::Null), Some(Value::Null)),
        ),
        (searched("Animals"), searched("The Wall")),
        "a searched album lists its stamp and outcome, an unsearched one nulls",
    );
    h.close().await;
}

#[tokio::test]
async fn list_albums_carries_each_albums_library_state() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    seed_two_album_library(&h.storage).await;

    let (status, body) = h.send("GET", "/api/albums", None).await;
    assert_eq!(StatusCode::OK, status);
    let albums = body.as_array().expect("albums");
    // Unified library state on each list item: released partly-filed →
    // missing; a track-less album reads upcoming.
    assert_eq!(
        "missing",
        album_by_title(albums, "Animals")["state"]
            .as_str()
            .expect("animals state")
    );
    assert_eq!(
        "upcoming",
        album_by_title(albums, "The Wall")["state"]
            .as_str()
            .expect("wall state")
    );
    h.close().await;
}

#[tokio::test]
async fn list_albums_filters_by_title_substring() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artist_id = seed_music_artist(&h.storage).await;
    for title in ["Animals", "The Wall"] {
        h.storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
    }
    let (status, body) = h.send("GET", "/api/albums?q=Animals", None).await;
    assert_eq!(StatusCode::OK, status);
    let albums = body.as_array().expect("albums");
    assert_eq!(1, albums.len(), "only the matching title is returned");
    assert_eq!("Animals", albums[0]["title"].as_str().expect("title"));
    h.close().await;
}

#[tokio::test]
async fn list_albums_limit_returns_the_first_matches_in_title_order() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artist_id = seed_music_artist(&h.storage).await;
    for title in ["Live C", "Live A", "The Wall", "Live B"] {
        h.storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
    }
    let (status, body) = h.send("GET", "/api/albums?q=live&limit=2", None).await;
    assert_eq!(StatusCode::OK, status);
    let titles: Vec<&str> = body
        .as_array()
        .expect("albums")
        .iter()
        .map(|album| album["title"].as_str().expect("title"))
        .collect();
    assert_eq!(vec!["Live A", "Live B"], titles);
    h.close().await;
}

#[tokio::test]
async fn list_albums_title_filter_ignores_case() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artist_id = seed_music_artist(&h.storage).await;
    for title in ["Love Deluxe", "The Wall"] {
        h.storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
    }
    for q in ["love", "LOVE", "dElUxE"] {
        let (status, body) = h.send("GET", &format!("/api/albums?q={q}"), None).await;
        assert_eq!(StatusCode::OK, status);
        let titles: Vec<&str> = body
            .as_array()
            .expect("albums")
            .iter()
            .map(|album| album["title"].as_str().expect("title"))
            .collect();
        assert_eq!(
            vec!["Love Deluxe"],
            titles,
            "q={q} matches the title whatever its case, like the artist filter",
        );
    }
    h.close().await;
}

#[tokio::test]
async fn list_artists_carries_album_counts_defaulting_absent_to_zero() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_artist(artist(2))
            .seed_album_counts(
                1,
                AlbumCounts {
                    total: 3,
                    monitored: 2,
                    held: 0,
                    complete: 0,
                },
            ),
    );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists", None).await;
    assert_eq!(StatusCode::OK, status);
    let artists = body.as_array().expect("artists");
    let by_id = |id: i64| {
        artists
            .iter()
            .find(|a| a["id"].as_i64() == Some(id))
            .unwrap_or_else(|| panic!("artist {id} in the list"))
    };
    let with_counts = by_id(1);
    assert_eq!(3, with_counts["album_count"].as_u64().expect("album_count"));
    assert_eq!(
        2,
        with_counts["monitored_album_count"]
            .as_u64()
            .expect("monitored_album_count")
    );
    let absent = by_id(2);
    assert_eq!(0, absent["album_count"].as_u64().expect("album_count"));
    assert_eq!(
        0,
        absent["monitored_album_count"]
            .as_u64()
            .expect("monitored_album_count")
    );
    h.close().await;
}

#[tokio::test]
async fn artist_list_items_carry_a_library_state() {
    // The artist (a rollup of its monitored albums) carries the unified library
    // state on the wire, the same field every library view exposes.
    let library = Arc::new(FakeArtistLibrary::default().seed_artist(artist(1)));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists", None).await;
    assert_eq!(StatusCode::OK, status);
    let row = &body.as_array().expect("artists")[0];
    let state = row["state"]
        .as_str()
        .expect("the artist list view carries a library state");
    assert!(
        ["downloading", "missing", "upcoming", "available"].contains(&state),
        "artist state is a library-state value: {state}",
    );
    h.close().await;
}

#[tokio::test]
async fn add_artist_defaults_monitored_true_and_returns_201() {
    let library = Arc::new(FakeArtistLibrary::default().seed_add_result(artist(1)));
    let h = harness(library).await;
    // Body omits `monitored` — it must default to true.
    let (status, body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "83d91898-7763-47d7-b03b-b92132375c47",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert!(body["monitored"].as_bool().expect("monitored"));
    h.close().await;
}

#[tokio::test]
async fn an_artist_add_fills_its_tracklists_then_searches_it_without_waiting() {
    let gate = Arc::new(Semaphore::new(0));
    let (steps_tx, mut steps) = unbounded_channel();
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_add_result(artist(4))
            .gate_missing_searches(Arc::clone(&gate))
            .report_steps(steps_tx),
    );
    let h = harness(library).await;

    let (status, _body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "83d91898-7763-47d7-b03b-b92132375c47",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1
            })),
        )
        .await;
    let started = vec![
        steps.recv().await.expect("a step"),
        steps.recv().await.expect("a step"),
    ];
    gate.add_permits(1);
    let finished = steps.recv().await.expect("a step");

    assert_eq!(
        (
            StatusCode::CREATED,
            vec!["fill 4".to_owned(), "search 4".to_owned()],
            "done 4".to_owned(),
        ),
        (status, started, finished),
        "the add answers while its search waits; the tracklists are filled before it",
    );
    h.close().await;
}

#[tokio::test]
async fn a_failed_search_after_an_artist_add_does_not_fail_the_add() {
    let (steps_tx, mut steps) = unbounded_channel();
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_add_result(artist(4))
            .fail_missing_search_of(4)
            .report_steps(steps_tx),
    );
    let h = harness(library).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "83d91898-7763-47d7-b03b-b92132375c47",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1
            })),
        )
        .await;
    let mut ran = Vec::new();
    for _ in 0..3 {
        ran.push(steps.recv().await.expect("a step"));
    }

    assert_eq!(
        (
            StatusCode::CREATED,
            Some(4),
            vec![
                "fill 4".to_owned(),
                "search 4".to_owned(),
                "done 4".to_owned()
            ],
        ),
        (status, body["id"].as_i64(), ran),
        "the search failed after the add answered 201 with the artist",
    );
    h.close().await;
}

fn music_frame(action: &str, artist_id: i64) -> Value {
    json!({
        "type": "library.update",
        "payload": {"media_type": "music", "action": action, "id": artist_id},
    })
}

async fn next_frame(frames: &mut Receiver<ServerEvent>) -> Value {
    let event = tokio::time::timeout(Duration::from_secs(10), frames.recv())
        .await
        .expect("a frame is sent")
        .expect("the hub is open");
    serde_json::to_value(event).expect("frame json")
}

fn artist_add() -> Value {
    json!({
        "mb_id": "83d91898-7763-47d7-b03b-b92132375c47",
        "root_folder_id": 3,
        "quality_profile_id": 2,
        "metadata_profile_id": 1
    })
}

// The frames each music add sends, the `changed` ones once its tracklists are
// filled and once its search ended.
#[tokio::test]
async fn a_music_add_tells_open_pages_once_filled_and_once_searched() {
    type Add = (
        &'static str,
        FakeArtistLibrary,
        &'static str,
        Value,
        &'static [&'static str],
    );
    let animals = album(31, 7, ReleaseType::Album, true);
    let holding = |addition: AlbumAddition| {
        FakeArtistLibrary::default()
            .seed_artist(artist(7))
            .seed_album_addition(addition)
    };
    let adds: [Add; 3] = [
        (
            "an artist",
            FakeArtistLibrary::default().seed_add_result(artist(7)),
            "/api/artists",
            artist_add(),
            &["added", "changed", "changed"],
        ),
        (
            "an album",
            holding(AlbumAddition::Added(animals.clone())),
            "/api/artists/7/albums",
            album_add(),
            &["added", "changed", "changed"],
        ),
        (
            "an album the artist holds",
            holding(AlbumAddition::Monitored(animals)),
            "/api/artists/7/albums",
            album_add(),
            &["changed", "changed"],
        ),
    ];
    let mut told = Vec::new();
    let mut expected = Vec::new();
    for (add, library, uri, body, actions) in adds {
        let h = harness(Arc::new(library)).await;
        let mut frames = h.hub.subscribe();

        let (status, _body) = h.send("POST", uri, Some(body)).await;
        assert!(status.is_success(), "{add} is answered, got {status}");
        let mut sent = Vec::new();
        for _ in actions {
            sent.push(next_frame(&mut frames).await);
        }
        told.push((add, sent));
        expected.push((
            add,
            actions
                .iter()
                .map(|action| music_frame(action, 7))
                .collect::<Vec<_>>(),
        ));
        h.close().await;
    }

    assert_eq!(
        expected, told,
        "each add names its artist once the tracklists are filled and again once searched; \
         only a new row is announced as added",
    );
}

#[tokio::test]
async fn a_music_adds_first_changed_frame_waits_for_the_tracklists_and_its_second_for_the_search() {
    let gate = Arc::new(Semaphore::new(0));
    let (steps_tx, mut steps) = unbounded_channel();
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_add_result(artist(4))
            .fail_missing_search_of(4)
            .gate_missing_searches(Arc::clone(&gate))
            .report_steps(steps_tx),
    );
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h.send("POST", "/api/artists", Some(artist_add())).await;
    let before_search = vec![next_frame(&mut frames).await, next_frame(&mut frames).await];
    let while_searching = (steps_until(&mut steps, "search 4").await, frames.is_empty());
    gate.add_permits(1);
    let after_search = next_frame(&mut frames).await;

    assert_eq!(
        (
            StatusCode::CREATED,
            vec![music_frame("added", 4), music_frame("changed", 4)],
            (vec!["fill 4".to_owned(), "search 4".to_owned()], true),
            music_frame("changed", 4),
        ),
        (status, before_search, while_searching, after_search),
        "the page learns of the tracklists before the search ends, and of the search's end \
         though it failed",
    );
    h.close().await;
}

async fn steps_until(steps: &mut UnboundedReceiver<String>, last: &str) -> Vec<String> {
    let mut seen = Vec::new();
    while seen.last().is_none_or(|step| step != last) {
        seen.push(steps.recv().await.expect("a step"));
    }
    seen
}

#[tokio::test]
async fn an_artist_delete_tells_open_lists_of_the_artist() {
    let library = Arc::new(FakeArtistLibrary::default().seed_artist(artist(4)));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h.send("DELETE", "/api/artists/4", None).await;

    let sent: Vec<Value> = std::iter::from_fn(|| frames.try_recv().ok())
        .map(|event| serde_json::to_value(event).expect("frame json"))
        .collect();
    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![json!({
                "type": "library.update",
                "payload": {"media_type": "music", "action": "removed", "id": 4},
            })],
        ),
        (status, sent),
        "a deleted artist is named in one removed frame",
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_rescan_tells_open_pages_of_its_artist() {
    let library = FakeArtistLibrary::default().seed_refresh(AlbumRefresh {
        rescan: AlbumRescanSummary {
            pruned: 1,
            ..AlbumRescanSummary::default()
        },
        tidied: 0,
    });
    let h = harness(Arc::new(library)).await;
    let artist = seed_music_artist(&h.storage).await;
    let album = seed_album(
        &h.storage,
        artist,
        "11111111-1111-1111-1111-111111111111",
        true,
    )
    .await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h
        .send("POST", &format!("/api/albums/{album}/refresh"), None)
        .await;

    assert_eq!(
        (StatusCode::OK, music_frame("changed", artist)),
        (status, next_frame(&mut frames).await),
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_refresh_whose_request_is_dropped_goes_on_to_its_end() {
    let gate = Arc::new(Semaphore::new(0));
    let (steps_tx, mut steps) = unbounded_channel();
    let h = harness(Arc::new(
        FakeArtistLibrary::default()
            .gate_changes(Arc::clone(&gate))
            .report_steps(steps_tx),
    ))
    .await;

    tokio::select! {
        answer = h.send("POST", "/api/albums/7/refresh", None) => panic!("answered while it was held: {answer:?}"),
        begun = steps.recv() => assert_eq!(Some("change 7".to_owned()), begun),
    }
    gate.add_permits(1);

    tokio::time::timeout(Duration::from_secs(10), async {
        while 0 < gate.available_permits() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the refresh takes the permit though nobody waits for its answer");
    h.close().await;
}

#[tokio::test]
async fn an_album_delete_tells_open_pages_of_its_artist() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artist = seed_music_artist(&h.storage).await;
    let album = seed_album(
        &h.storage,
        artist,
        "11111111-1111-1111-1111-111111111111",
        true,
    )
    .await;
    let mut frames = h.hub.subscribe();

    let (status, _body) = h
        .send("DELETE", &format!("/api/albums/{album}"), None)
        .await;

    let sent: Vec<Value> = std::iter::from_fn(|| frames.try_recv().ok())
        .map(|event| serde_json::to_value(event).expect("frame json"))
        .collect();
    assert_eq!(
        (
            StatusCode::NO_CONTENT,
            vec![json!({
                "type": "library.update",
                "payload": {"media_type": "music", "action": "changed", "id": artist},
            })],
        ),
        (status, sent),
    );
    h.close().await;
}

// The router's time limit and a browser that goes away drop a request alike.
#[tokio::test]
async fn a_music_change_whose_request_is_dropped_while_it_waits_ends_and_tells_open_pages() {
    let mapping = json!({"files": [{"index": 0, "token": "token-0", "track_id": 7}]});
    let mut told = Vec::new();
    let mut expected = Vec::new();
    for (method, change, body, action) in [
        ("DELETE", "/api/artists/4", None, "removed"),
        ("DELETE", "/api/albums/ALBUM", None, "changed"),
        (
            "POST",
            "/api/albums/ALBUM/manual-import/9",
            Some(mapping),
            "changed",
        ),
    ] {
        let gate = Arc::new(Semaphore::new(0));
        let (steps_tx, mut steps) = unbounded_channel();
        let h = harness(Arc::new(
            FakeArtistLibrary::default()
                .seed_artist(artist(4))
                .gate_changes(Arc::clone(&gate))
                .report_steps(steps_tx),
        ))
        .await;
        let owner = seed_music_artist(&h.storage).await;
        let album = seed_album(&h.storage, owner, MONITORED_MB, true).await;
        let uri = change.replace("ALBUM", &album.to_string());
        let mut frames = h.hub.subscribe();

        tokio::select! {
            answer = h.send(method, &uri, body) => panic!("{uri} answered while it was held: {answer:?}"),
            begun = steps.recv() => assert!(begun.is_some(), "{uri} reaches the library"),
        }
        gate.add_permits(1);

        told.push((change, next_frame(&mut frames).await));
        let named = if action == "removed" { 4 } else { owner };
        expected.push((change, music_frame(action, named)));
        h.close().await;
    }

    assert_eq!(expected, told);
}

#[tokio::test]
async fn a_song_delete_whose_request_is_dropped_once_the_file_went_deletes_its_row() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let owner = seed_music_artist(&h.storage).await;
    let album = seed_album(&h.storage, owner, MONITORED_MB, true).await;
    let music = TempDir::new().expect("a music folder");
    let (file, path) = seed_song_on_disk(&h.storage, album, &music).await;
    let mut frames = h.hub.subscribe();
    let uri = format!(
        "/api/albums/{album}/files/{file}?delete_from_disk=true&size_bytes=5&path={}",
        path.display()
    );

    let request = json_request("DELETE", &uri, &[bearer(&h.key)], None);
    drop_once_gone(&h.router, request, &path).await;

    assert_eq!(
        (music_frame("changed", owner), Vec::new()),
        (
            next_frame(&mut frames).await,
            h.storage
                .track_files()
                .all_paths()
                .await
                .expect("the rows read"),
        ),
        "the row goes with its file, and open pages are told",
    );
    h.close().await;
}

async fn seed_song_on_disk(storage: &Storage, album_id: i64, music: &TempDir) -> (i64, PathBuf) {
    storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: music.path().display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("a root folder");
    let path = music.path().join("01.flac");
    std::fs::write(&path, b"audio").expect("the song is written");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Dogs".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("a track");
    let file = storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track.id,
            path.display().to_string(),
            5,
            None,
            None,
            at(2),
        ))
        .await
        .expect("a track file");
    (file.id, path)
}

#[tokio::test]
async fn add_artist_with_provider_unconfigured_is_503() {
    let h = harness_disabled().await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "83d91898-7763-47d7-b03b-b92132375c47",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1,
                "monitored": true
            })),
        )
        .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn add_artist_listing_more_release_groups_than_cider_adds_is_422_with_the_sentence() {
    let library = Arc::new(FakeArtistLibrary::default().seed_error(
        ImportError::TooManyReleaseGroups {
            listed: 1_500,
            limit: 1_000,
        },
    ));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "89ad4ac3-39f7-470e-963a-56509c546377",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1
            })),
        )
        .await;
    assert_eq!(StatusCode::UNPROCESSABLE_ENTITY, status);
    assert_eq!(
        json!({
            "code": "unprocessable",
            "message": "the artist lists 1500 release groups, more than the 1000 cider adds; \
                        the artist was not added"
        }),
        body,
        "the add is refused with a sentence naming the listed count and the bound",
    );
    h.close().await;
}

#[tokio::test]
async fn add_artist_with_a_malformed_picked_release_group_is_400() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "89ad4ac3-39f7-470e-963a-56509c546377",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1,
                "release_group_mb_id": "not-a-uuid"
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    h.close().await;
}

#[tokio::test]
async fn add_artist_naming_a_release_group_the_artist_does_not_list_is_422() {
    let library = Arc::new(FakeArtistLibrary::default().seed_error(
        ImportError::ReleaseGroupNotListed {
            release_group: "b1392450-e666-3926-a536-22c65f834433".to_owned(),
        },
    ));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/artists",
            Some(json!({
                "mb_id": "89ad4ac3-39f7-470e-963a-56509c546377",
                "root_folder_id": 3,
                "quality_profile_id": 2,
                "metadata_profile_id": 1,
                "release_group_mb_id": "b1392450-e666-3926-a536-22c65f834433"
            })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "code": "unprocessable",
                "message": "MusicBrainz does not credit the artist with release group \
                            b1392450-e666-3926-a536-22c65f834433, or does not know it; nothing \
                            was added"
            })
        ),
        (status, body),
    );
    h.close().await;
}

const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";

fn album_add() -> Value {
    json!({ "release_group_mb_id": OK_COMPUTER })
}

// A library holding artist 7, reporting each tracklist fill and search on `steps`.
fn held_artist_library(
    addition: AlbumAddition,
    steps: UnboundedSender<String>,
) -> FakeArtistLibrary {
    FakeArtistLibrary::default()
        .seed_artist(artist(7))
        .seed_album_addition(addition)
        .report_steps(steps)
}

// Whatever a spawned search sent once the runtime ran it.
async fn steps_sent(steps: &mut UnboundedReceiver<String>) -> Vec<String> {
    tokio::task::yield_now().await;
    std::iter::from_fn(|| steps.try_recv().ok()).collect()
}

#[tokio::test]
async fn adding_an_album_to_a_held_artist_answers_201_tells_open_lists_of_the_artist_and_searches_only_that_album()
 {
    let (steps_tx, mut steps) = unbounded_channel();
    let library = Arc::new(held_artist_library(
        AlbumAddition::Added(album(31, 7, ReleaseType::Album, true)),
        steps_tx,
    ));
    let h = harness(Arc::clone(&library)).await;
    let mut frames = h.hub.subscribe();

    let (status, body) = h
        .send("POST", "/api/artists/7/albums", Some(album_add()))
        .await;

    let announced = next_frame(&mut frames).await;
    let searched = vec![
        steps.recv().await.expect("a step"),
        steps.recv().await.expect("a step"),
    ];
    assert_eq!(
        (
            StatusCode::CREATED,
            (Some(31), Some(true)),
            music_frame("added", 7),
            vec!["fill 7".to_owned(), "album 31".to_owned()],
            Vec::<String>::new(),
            vec![(7, OK_COMPUTER.to_owned())],
        ),
        (
            status,
            (body["id"].as_i64(), body["monitored"].as_bool()),
            announced,
            searched,
            steps_sent(&mut steps).await,
            library.albums_added_to_artists(),
        ),
        "the album is answered, the artist named in an added frame first, and only that album \
         searched once its artist's tracklists are filled",
    );
    h.close().await;
}

#[tokio::test]
async fn adding_an_album_the_artist_already_holds_answers_200_and_publishes_no_added_frame() {
    let (steps_tx, mut steps) = unbounded_channel();
    let library = Arc::new(held_artist_library(
        AlbumAddition::Monitored(album(31, 7, ReleaseType::Album, true)),
        steps_tx,
    ));
    let h = harness(library).await;
    let mut frames = h.hub.subscribe();

    let (status, body) = h
        .send("POST", "/api/artists/7/albums", Some(album_add()))
        .await;

    let searched = vec![
        steps.recv().await.expect("a step"),
        steps.recv().await.expect("a step"),
    ];
    assert_eq!(
        (
            StatusCode::OK,
            Some(true),
            music_frame("changed", 7),
            vec!["fill 7".to_owned(), "album 31".to_owned()],
        ),
        (
            status,
            body["monitored"].as_bool(),
            next_frame(&mut frames).await,
            searched,
        ),
        "a held album is answered monitored, its artist never named as added, and searched",
    );
    h.close().await;
}

struct StudioAlbumsCase {
    h: Harness,
    steps: UnboundedReceiver<String>,
    frames: Receiver<ServerEvent>,
}

impl StudioAlbumsCase {
    async fn lacking(albums: u64) -> Self {
        let (steps_tx, steps) = unbounded_channel();
        let library = FakeArtistLibrary::default()
            .seed_artist(artist(7))
            .seed_studio_albums_lacking(albums)
            .report_steps(steps_tx);
        let h = harness(Arc::new(library)).await;
        let frames = h.hub.subscribe();
        Self { h, steps, frames }
    }

    async fn get(&self, body: Value) -> (StatusCode, Value) {
        self.h
            .send("POST", "/api/artists/7/studio-albums", Some(body))
            .await
    }
}

#[tokio::test]
async fn getting_an_artists_studio_albums_answers_their_count_then_fills_and_searches_the_artist() {
    let mut case = StudioAlbumsCase::lacking(64).await;

    let answer = case.get(json!({ "albums": 64 })).await;
    let ran = steps_until(&mut case.steps, "done 7").await;
    let told = vec![
        next_frame(&mut case.frames).await,
        next_frame(&mut case.frames).await,
    ];

    assert_eq!(
        (
            (StatusCode::OK, json!({ "albums": 64 })),
            vec![
                "fill 7".to_owned(),
                "search 7".to_owned(),
                "done 7".to_owned()
            ],
            vec![music_frame("changed", 7), music_frame("changed", 7)],
        ),
        (answer, ran, told),
        "the count is answered; the tracklists are filled before the artist's search, and open \
         pages told after each",
    );
    case.h.close().await;
}

#[tokio::test]
async fn getting_an_artists_studio_albums_with_none_lacking_searches_nothing() {
    let mut case = StudioAlbumsCase::lacking(0).await;

    let answer = case.get(json!({ "albums": 0 })).await;

    assert_eq!(
        (
            (StatusCode::OK, json!({ "albums": 0 })),
            Vec::<String>::new(),
            true,
        ),
        (
            answer,
            steps_sent(&mut case.steps).await,
            case.frames.is_empty()
        ),
        "with nothing to get, nothing is filled, searched or announced",
    );
    case.h.close().await;
}

#[tokio::test]
async fn getting_another_number_of_studio_albums_than_the_artist_lacks_is_409_and_starts_nothing() {
    let mut case = StudioAlbumsCase::lacking(66).await;

    let answer = case.get(json!({ "albums": 1 })).await;

    assert_eq!(
        (
            (
                StatusCode::CONFLICT,
                json!({
                    "code": "conflict",
                    "message": "the number of studio albums to get is now 66, not 1, so nothing \
                                was changed",
                }),
            ),
            Vec::<String>::new(),
            true,
        ),
        (
            answer,
            steps_sent(&mut case.steps).await,
            case.frames.is_empty()
        ),
        "the refusal says today's number, and nothing is filled, searched or announced",
    );
    case.h.close().await;
}

#[tokio::test]
async fn getting_studio_albums_without_their_number_or_with_another_key_is_400() {
    let mut case = StudioAlbumsCase::lacking(3).await;

    let mut statuses = Vec::new();
    for body in [json!({}), json!({ "albums": 3, "types": ["ep"] })] {
        statuses.push(case.get(body).await.0);
    }

    assert_eq!(
        (vec![StatusCode::BAD_REQUEST; 2], Vec::<String>::new()),
        (statuses, steps_sent(&mut case.steps).await),
        "the number is required and no other key is taken; nothing starts",
    );
    case.h.close().await;
}

#[tokio::test]
async fn getting_the_studio_albums_of_an_unknown_artist_is_404() {
    let h = harness(Arc::new(
        FakeArtistLibrary::default().seed_studio_albums_lacking(3),
    ))
    .await;

    let (status, _) = h
        .send(
            "POST",
            "/api/artists/7/studio-albums",
            Some(json!({ "albums": 3 })),
        )
        .await;

    assert_eq!(StatusCode::NOT_FOUND, status, "no artist has id 7");
    h.close().await;
}

#[tokio::test]
async fn getting_studio_albums_without_a_music_library_is_503() {
    let h = harness_disabled().await;

    let (status, _) = h
        .send(
            "POST",
            "/api/artists/7/studio-albums",
            Some(json!({ "albums": 3 })),
        )
        .await;

    assert_eq!(
        StatusCode::SERVICE_UNAVAILABLE,
        status,
        "the music library is off",
    );
    h.close().await;
}

#[tokio::test]
async fn artist_detail_serves_the_studio_albums_lacking() {
    let detail = ArtistDetail {
        studio_albums_lacking: 64,
        ..bare_detail(artist(1))
    };
    let h = harness(Arc::new(FakeArtistLibrary::default().seed_detail(detail))).await;

    let (_, body) = h.send("GET", "/api/artists/1", None).await;

    assert_eq!(
        Some(64),
        body["studio_albums_lacking"].as_u64(),
        "the artist's detail names how many there are to get",
    );
    h.close().await;
}

fn held_by_another_artist() -> ImportError {
    ImportError::ReleaseGroupHeldByAnotherArtist {
        release_group: OK_COMPUTER.to_owned(),
    }
}

fn not_credited() -> ImportError {
    ImportError::ReleaseGroupNotListed {
        release_group: OK_COMPUTER.to_owned(),
    }
}

// What the library answers with, `None` when it is never asked or finds no artist.
type AlbumAddCase = (
    &'static str,
    Option<fn() -> ImportError>,
    i64,
    Value,
    StatusCode,
);

#[tokio::test]
async fn adding_an_album_answers_400_404_409_422_and_503_as_it_must() {
    let cases: [AlbumAddCase; 5] = [
        (
            "a malformed id",
            None,
            7,
            json!({ "release_group_mb_id": "not-a-uuid" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "an unknown key",
            None,
            7,
            json!({ "release_group_mb_id": OK_COMPUTER, "monitored": true }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "no such artist",
            None,
            8,
            album_add(),
            StatusCode::NOT_FOUND,
        ),
        (
            "another artist's album",
            Some(held_by_another_artist),
            7,
            album_add(),
            StatusCode::CONFLICT,
        ),
        (
            "an uncredited group",
            Some(not_credited),
            7,
            album_add(),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ];
    let mut answered = Vec::new();
    for (case, refusal, artist_id, body, _status) in &cases {
        let (steps_tx, mut steps) = unbounded_channel();
        let library = held_artist_library(
            AlbumAddition::Added(album(31, 7, ReleaseType::Album, true)),
            steps_tx,
        );
        let library = match refusal {
            Some(error) => library.seed_error(error()),
            None => library,
        };
        let h = harness(Arc::new(library)).await;
        let (status, reply) = h
            .send(
                "POST",
                &format!("/api/artists/{artist_id}/albums"),
                Some(body.clone()),
            )
            .await;
        answered.push((*case, status, steps_sent(&mut steps).await.len()));
        if status == StatusCode::CONFLICT {
            assert_eq!(
                json!({
                    "code": "conflict",
                    "message": format!(
                        "release group {OK_COMPUTER} is another artist's album in the library; \
                         nothing was added"
                    ),
                }),
                reply,
                "the 409 names the release group",
            );
        }
        h.close().await;
    }
    let disabled = harness_disabled().await;
    let (status, _reply) = disabled
        .send("POST", "/api/artists/7/albums", Some(album_add()))
        .await;
    answered.push(("music disabled", status, 0));
    disabled.close().await;

    let expected: Vec<(&str, StatusCode, usize)> = cases
        .iter()
        .map(|(case, _error, _artist, _body, status)| (*case, *status, 0))
        .chain([("music disabled", StatusCode::SERVICE_UNAVAILABLE, 0)])
        .collect();
    assert_eq!(
        expected, answered,
        "each refusal answers its status and starts no search",
    );
}

#[tokio::test]
async fn monitoring_an_artist_its_profile_allows_nothing_of_is_409_naming_the_profile() {
    let library = Arc::new(FakeArtistLibrary::default().seed_error(
        ImportError::ProfileAllowsNoRelease {
            profile: "None".to_owned(),
        },
    ));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/artists/1",
            Some(json!({ "monitored": true })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!({
                "code": "conflict",
                "message": "the metadata profile \"None\" allows none of the albums this \
                            artist's discography lists, so none was monitored; give the \
                            artist a profile that allows them, or monitor an album on its own"
            })
        ),
        (status, body),
    );
    h.close().await;
}

async fn default_profile_id(h: &Harness) -> i64 {
    h.storage
        .metadata_profiles()
        .default_profile()
        .await
        .expect("the default profile")
        .id
}

#[tokio::test]
async fn the_default_profile_is_listed_as_seeded_and_default_and_cannot_be_deleted() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let id = default_profile_id(&h).await;

    let (_, list) = h.send("GET", "/api/metadata-profiles", None).await;
    let (status, _body) = h
        .send("DELETE", &format!("/api/metadata-profiles/{id}"), None)
        .await;

    assert_eq!(
        (
            json!([
                {
                    "id": 1,
                    "name": "Standard",
                    "kind": "Standard",
                    "allowed_release_types": ["Album", "Ep", "Live", "Soundtrack"],
                    "seeded": true,
                    "is_default": false,
                    "created_at": "1970-01-01T00:00:00+00:00"
                },
                {
                    "id": 2,
                    "name": "None",
                    "kind": "None",
                    "allowed_release_types": [],
                    "seeded": true,
                    "is_default": false,
                    "created_at": "1970-01-01T00:00:00+00:00"
                },
                {
                    "id": 3,
                    "name": "Compilations",
                    "kind": "Compilations",
                    "allowed_release_types": ["Album", "Ep", "Live", "Soundtrack", "Compilation"],
                    "seeded": true,
                    "is_default": false,
                    "created_at": "1970-01-01T00:00:00+00:00"
                },
                {
                    "id": id,
                    "name": "Albums only",
                    "kind": "AlbumsOnly",
                    "allowed_release_types": ["Album"],
                    "seeded": true,
                    "is_default": true,
                    "created_at": "1970-01-01T00:00:00+00:00"
                }
            ]),
            StatusCode::CONFLICT,
            true,
        ),
        (
            list,
            status,
            h.storage
                .metadata_profiles()
                .by_id(id)
                .await
                .expect("by_id")
                .is_some()
        ),
        "the default is listed seeded and default, and its delete is refused",
    );
    h.close().await;
}

#[tokio::test]
async fn a_kind_change_on_the_default_profile_is_409_and_an_edit_keeps_it_default() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let id = default_profile_id(&h).await;

    let (kind_status, refusal) = h
        .send(
            "PATCH",
            &format!("/api/metadata-profiles/{id}"),
            Some(json!({
                "name": "Albums only",
                "kind": "Standard",
                "allowed_release_types": ["Album"]
            })),
        )
        .await;
    let (edit_status, edited) = h
        .send(
            "PATCH",
            &format!("/api/metadata-profiles/{id}"),
            Some(json!({
                "name": "Albums and EPs",
                "kind": "AlbumsOnly",
                "allowed_release_types": ["Album", "Ep"]
            })),
        )
        .await;

    assert_eq!(
        (
            StatusCode::CONFLICT,
            json!({
                "code": "conflict",
                "message": format!(
                    "metadata profile {id} is a seeded profile; its kind (AlbumsOnly) cannot be \
                     changed"
                )
            }),
            StatusCode::OK,
            json!({
                "id": id,
                "name": "Albums and EPs",
                "kind": "AlbumsOnly",
                "allowed_release_types": ["Album", "Ep"],
                "seeded": true,
                "is_default": true,
                "created_at": "1970-01-01T00:00:00+00:00"
            }),
        ),
        (kind_status, refusal, edit_status, edited),
        "the default's kind is fixed, and an edit of its name and types keeps it the default",
    );
    h.close().await;
}

#[tokio::test]
async fn lookup_maps_classified_provider_errors() {
    // The composition root classifies MusicBrainz failures into these
    // `ImportError` variants; the API maps each to its HTTP status. The
    // adapter crate `cider-metadata` is not nameable here (deps:check), so the
    // pre-classified variants are exercised directly — the orchestration's own
    // `map_metadata_error` is unit-tested in `apps/ciderd`.
    for (err, expected) in [
        (
            ImportError::ProviderRateLimited,
            StatusCode::TOO_MANY_REQUESTS,
        ),
        (
            ImportError::MetadataNotFound {
                query: "x".to_owned(),
            },
            StatusCode::NOT_FOUND,
        ),
    ] {
        let library = Arc::new(FakeArtistLibrary::default().seed_error(err));
        let h = harness(library).await;
        let (status, _body) = h.send("GET", "/api/artists/lookup?query=x", None).await;
        assert_eq!(expected, status);
        h.close().await;
    }
}

#[tokio::test]
async fn a_lookup_with_no_words_answers_an_empty_list_and_asks_nobody() {
    for uri in [
        "/api/artists/lookup?query=",
        "/api/artists/lookup?query=%20%09",
        "/api/albums/lookup?query=",
        "/api/albums/lookup?query=%20%09",
    ] {
        let refusing = FakeArtistLibrary::default().seed_error(ImportError::ProviderRateLimited);
        let h = harness(Arc::new(refusing)).await;

        let answer = h.send("GET", uri, None).await;

        assert_eq!((StatusCode::OK, json!([])), answer, "{uri}");
        h.close().await;
    }
}

#[tokio::test]
async fn lookup_query_resolves_before_id_route_with_numeric_lookalike() {
    // A query param does not collide with `/{id}` because `lookup` is a literal
    // segment registered first. A numeric query string still routes to lookup.
    let library = Arc::new(FakeArtistLibrary::default().seed_candidates(Vec::new()));
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists/lookup?query=42", None).await;
    assert_eq!(StatusCode::OK, status);
    assert!(body.as_array().expect("array").is_empty());
    h.close().await;
}

#[tokio::test]
async fn an_artist_delete_keeps_its_files_unless_asked() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_artist(artist(2)),
    );
    let h = harness(Arc::clone(&library)).await;

    let (omitted_status, _body) = h.send("DELETE", "/api/artists/1", None).await;
    let omitted = library.last_delete_artist();
    let (asked_status, _body) = h
        .send("DELETE", "/api/artists/2?delete_files=true", None)
        .await;
    let asked = library.last_delete_artist();

    assert_eq!(
        (
            (StatusCode::NO_CONTENT, Some((1, false))),
            (StatusCode::NO_CONTENT, Some((2, true))),
        ),
        ((omitted_status, omitted), (asked_status, asked)),
        "without delete_files the files stay; delete_files=true removes them",
    );
    h.close().await;
}

#[tokio::test]
async fn album_monitor_toggle_returns_updated_album() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5",
            Some(json!({ "monitored": false })),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert!(!body["monitored"].as_bool().expect("monitored"));
    h.close().await;
}

#[tokio::test]
async fn get_album_answers_no_genre_for_an_album_none_is_known_of() {
    let detail = AlbumDetail {
        genres: None,
        ..animals_detail()
    };
    let library = Arc::new(FakeArtistLibrary::default().seed_album_detail(detail));
    let h = harness(library).await;

    let (status, body) = h.send("GET", "/api/albums/5", None).await;

    assert_eq!(
        (StatusCode::OK, json!([])),
        (status, body["genres"].clone())
    );
    h.close().await;
}

#[tokio::test]
async fn get_album_names_the_tracks_off_the_standard_edition() {
    let detail = AlbumDetail {
        tracks: vec![
            track(10, 5, 1, 1, "Pigs on the Wing"),
            track(11, 5, 1, 2, "Dogs (Bonus Remix)"),
            track(12, 5, 1, 3, "Sheep (Demo)"),
        ],
        edition_extras: HashMap::from([(11, EditionExtra::Optional), (12, EditionExtra::Wanted)]),
        ..animals_detail()
    };
    let library = Arc::new(FakeArtistLibrary::default().seed_album_detail(detail));
    let h = harness(library).await;

    let (status, body) = h.send("GET", "/api/albums/5", None).await;

    let marks: Vec<Value> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| track["edition_extra"].clone())
        .collect();
    assert_eq!(
        (
            StatusCode::OK,
            vec![Value::Null, json!("optional"), json!("wanted")],
        ),
        (status, marks),
        "a track on the standard edition carries no mark, the others their standing",
    );
    h.close().await;
}

#[tokio::test]
async fn get_album_reads_a_file_less_optional_track_as_optional_not_missing() {
    let detail = AlbumDetail {
        tracks: vec![
            track(10, 5, 1, 1, "Pigs on the Wing"),
            track(11, 5, 1, 2, "Dogs (Bonus Remix)"),
            track(12, 5, 1, 3, "Sheep (Demo)"),
            track(13, 5, 1, 4, "Pigs (Live)"),
        ],
        tracks_with_files: HashSet::from([10, 13]),
        edition_extras: HashMap::from([
            (11, EditionExtra::Optional),
            (12, EditionExtra::Wanted),
            (13, EditionExtra::Optional),
        ]),
        ..animals_detail()
    };
    let library = Arc::new(FakeArtistLibrary::default().seed_album_detail(detail));
    let h = harness(library).await;

    let (status, body) = h.send("GET", "/api/albums/5", None).await;

    let states: Vec<Value> = body["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| track["state"].clone())
        .collect();
    assert_eq!(
        (
            StatusCode::OK,
            vec![
                json!("available"),
                json!("optional"),
                json!("missing"),
                json!("available"),
            ],
        ),
        (status, states),
        "only a file-less optional track reads optional; a re-wanted one is missing, a filed one available",
    );
    h.close().await;
}

// In a fresh database the artist is id 1 and the albums `[1, 2]`.
async fn store_albums(storage: &Storage) -> [i64; 2] {
    use cider_core::MediaType;
    use cider_storage::{NewAlbum, NewArtist, NewRootFolder};

    let root_folder_id = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root folder")
        .id;
    let quality_profile_id = storage
        .quality_profiles()
        .list()
        .await
        .expect("quality profiles")
        .into_iter()
        .find(|profile| profile.profile.media_type == MediaType::Music)
        .expect("a seeded music quality profile")
        .id;
    let artist_id = storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: 1,
            quality_profile_id,
            root_folder_id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("stored artist")
        .id;
    let mut albums = [0; 2];
    for (index, title) in ["Animals", "Meddle"].into_iter().enumerate() {
        albums[index] = storage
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
            .expect("stored album")
            .id;
    }
    albums
}

#[tokio::test]
async fn artist_and_album_detail_carry_the_album_notes() {
    // Both hold their one track at the cutoff. Album 1 is unmonitored because its
    // import reached it, and the track refresh compared it with its standard
    // edition; album 2 was unmonitored by hand and never compared.
    use cider_storage::{ActivitySubject, AutoUnmonitorReason, NewTrack};

    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_detail(ArtistDetail {
                albums: vec![
                    album(1, 1, ReleaseType::Album, false),
                    album(2, 1, ReleaseType::Album, false),
                ],
                ..bare_detail(artist(1))
            })
            .seed_album_detail(AlbumDetail {
                album: album(1, 1, ReleaseType::Album, false),
                ..animals_detail()
            }),
    );
    let h = harness(library).await;
    assert_eq!(
        [1, 2],
        store_albums(&h.storage).await,
        "the stored ids match the fake's"
    );
    for album_id in [1, 2] {
        let track = h
            .storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Pigs on the Wing".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        h.storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track.id,
                format!("/data/music/{album_id}.flac"),
                1,
                Some(QualityTier::Flac),
                None,
                at(5_000),
            ))
            .await
            .expect("track file");
    }
    h.storage
        .activity_events()
        .auto_unmonitor(
            ActivitySubject::Album(1),
            AutoUnmonitorReason::CutoffReached,
            at(7_000),
        )
        .await
        .expect("auto-unmonitor");
    h.storage
        .albums()
        .set_monitored(2, false)
        .await
        .expect("unmonitor by hand");
    h.storage
        .tracks()
        .mark_edition_extras(1, &[], at(6_000))
        .await
        .expect("compare album 1 with its standard edition");

    let (_, artist_detail) = h.send("GET", "/api/artists/1", None).await;
    let (_, album_detail) = h.send("GET", "/api/albums/1", None).await;
    let notes = |album: &Value| {
        (
            album.get("best_quality_reached").cloned(),
            album.get("edition_judged_at").cloned(),
        )
    };

    let judged = Some(json!(rfc3339::print(at(6_000))));
    assert_eq!(
        (
            vec![
                (Some(json!(true)), judged.clone()),
                (Some(json!(false)), Some(Value::Null)),
            ],
            (Some(json!(true)), judged),
        ),
        (
            artist_detail["albums"]
                .as_array()
                .expect("albums")
                .iter()
                .map(notes)
                .collect::<Vec<_>>(),
            notes(&album_detail["album"]),
        ),
        "the album cider stopped watching says its best quality is reached and carries \
         its edition date on both surfaces; the other says neither",
    );
    h.close().await;
}

#[tokio::test]
async fn patch_track_monitored_wants_an_optional_track_again_and_can_undo_it() {
    let library =
        Arc::new(FakeArtistLibrary::default().seed_track((1, 5, 11), Some(EditionExtra::Optional)));
    let h = harness(Arc::clone(&library)).await;

    let (wanted, _) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5/tracks/11",
            Some(json!({ "monitored": true })),
        )
        .await;
    let after_want = library.track_mark((1, 5, 11));
    let (optional, _) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5/tracks/11",
            Some(json!({ "monitored": false })),
        )
        .await;

    assert_eq!(
        (
            (StatusCode::NO_CONTENT, Some(EditionExtra::Wanted)),
            (StatusCode::NO_CONTENT, Some(EditionExtra::Optional)),
        ),
        (
            (wanted, after_want),
            (optional, library.track_mark((1, 5, 11))),
        ),
        "wanting the optional track stores it wanted, and unwanting it makes it optional again",
    );
    h.close().await;
}

#[tokio::test]
async fn patch_track_monitored_never_makes_a_standard_edition_track_optional() {
    let library = Arc::new(FakeArtistLibrary::default().seed_track((1, 5, 10), None));
    let h = harness(Arc::clone(&library)).await;

    let (refused, _) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5/tracks/10",
            Some(json!({ "monitored": false })),
        )
        .await;
    let (already_wanted, _) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5/tracks/10",
            Some(json!({ "monitored": true })),
        )
        .await;
    let (unknown, _) = h
        .send(
            "PATCH",
            "/api/artists/1/albums/5/tracks/99",
            Some(json!({ "monitored": true })),
        )
        .await;

    assert_eq!(
        (
            StatusCode::CONFLICT,
            StatusCode::NO_CONTENT,
            StatusCode::NOT_FOUND,
            None,
        ),
        (
            refused,
            already_wanted,
            unknown,
            library.track_mark((1, 5, 10))
        ),
        "a standard-edition track refuses to become optional, is already wanted, keeps no \
         mark, and an unknown track is not found",
    );
    h.close().await;
}

#[tokio::test]
async fn album_search_returns_ranked_releases() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_album(1, 5, album(5, 1, ReleaseType::Album, true))
            .seed_releases(vec![release("rid", 100)]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/artists/1/albums/5/search", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        "rid",
        body["releases"][0]["release_id"]
            .as_str()
            .expect("release_id"),
        "the seeded release is the first ranked release",
    );
    h.close().await;
}

#[tokio::test]
async fn album_search_names_the_indexers_that_failed_beside_the_releases() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_album(1, 5, album(5, 1, ReleaseType::Album, true))
            .seed_releases(vec![release("rid", 100)])
            .seed_failures(vec![IndexerFailureView {
                indexer: "MixtapeTorrent".to_owned(),
                reason: "deadline has elapsed".to_owned(),
            }]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/artists/1/albums/5/search", None).await;
    assert_eq!(
        (
            StatusCode::OK,
            json!("rid"),
            json!([{ "indexer": "MixtapeTorrent", "reason": "deadline has elapsed" }]),
        ),
        (
            status,
            body["releases"][0]["release_id"].clone(),
            body["failures"].clone(),
        ),
        "the other indexers' release and the failed indexer both reach the caller",
    );
    h.close().await;
}

#[tokio::test]
async fn artist_search_returns_ranked_releases() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_releases(vec![release("rid", 100)]),
    );
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/artists/1/search", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(
        "rid",
        body["releases"][0]["release_id"]
            .as_str()
            .expect("release_id"),
        "the seeded release is the first ranked release",
    );
    h.close().await;
}

#[tokio::test]
async fn artist_search_unknown_artist_is_404() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(library).await;
    let (status, _body) = h.send("POST", "/api/artists/9/search", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn artist_search_missing_returns_200_with_the_run_tally() {
    let library = Arc::new(FakeArtistLibrary::default().seed_artist(artist(1)));
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/artists/1/search-missing", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!(1, body["considered"].as_u64().expect("considered"));
    assert_eq!(1, body["grabbed"].as_u64().expect("grabbed"));
    assert_eq!(0, body["rejected"].as_u64().expect("rejected"));
    assert_eq!(2, body["unreached"].as_u64().expect("unreached"));
    h.close().await;
}

#[tokio::test]
async fn artist_search_missing_unknown_artist_is_404() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(library).await;
    let (status, _body) = h.send("POST", "/api/artists/9/search-missing", None).await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    h.close().await;
}

#[tokio::test]
async fn album_search_missing_returns_200_with_the_run_tally() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(library).await;
    let (status, body) = h.send("POST", "/api/albums/5/search-missing", None).await;
    assert_eq!(
        (
            StatusCode::OK,
            json!({
                "considered": 1, "grabbed": 1, "rejected": 0, "errored": 0,
                "unmatched": 0, "unreached": 0,
            }),
        ),
        (status, body),
        "the album's search-missing answers the run tally",
    );
    h.close().await;
}

#[tokio::test]
async fn album_search_missing_unknown_album_is_404() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, _body) = h.send("POST", "/api/albums/9/search-missing", None).await;
    assert_eq!(
        StatusCode::NOT_FOUND,
        status,
        "an unknown album's search-missing is a 404"
    );
    h.close().await;
}

#[tokio::test]
async fn album_search_missing_is_503_while_music_is_disabled() {
    let h = harness_disabled().await;
    let (status, _body) = h.send("POST", "/api/albums/5/search-missing", None).await;
    assert_eq!(
        StatusCode::SERVICE_UNAVAILABLE,
        status,
        "the album's search-missing is a 503 while music is disabled"
    );
    h.close().await;
}

// An album to store: of its tracks, the first `filed` hold a file and the last
// `optional` are off the standard edition.
#[derive(Clone)]
struct ShelfAlbum {
    title: &'static str,
    released_at: Option<jiff::Timestamp>,
    monitored: bool,
    tracks: u16,
    filed: u16,
    optional: u16,
}

const MISSING_ALBUM: ShelfAlbum = ShelfAlbum {
    title: "Missing",
    released_at: None,
    monitored: true,
    tracks: 1,
    filed: 0,
    optional: 0,
};

async fn store_album(storage: &Storage, artist_id: i64, album: &ShelfAlbum) -> i64 {
    let album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: None,
            title: album.title.to_owned(),
            release_type: ReleaseType::Album,
            released_at: album.released_at,
            monitored: album.monitored,
        })
        .await
        .expect("album")
        .id;
    let mut tracks = Vec::new();
    for number in 1..=album.tracks {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: format!("Track {number}"),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        tracks.push(track.id);
    }
    let standard = usize::from(album.tracks - album.optional);
    storage
        .tracks()
        .mark_edition_extras(album_id, &tracks[standard..], at(10))
        .await
        .expect("mark");
    for track in &tracks[..usize::from(album.filed)] {
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                *track,
                format!("/music/{track}.flac"),
                1,
                None,
                None,
                at(3_000),
            ))
            .await
            .expect("file");
    }
    album_id
}

async fn store_artists(storage: &Storage, names: &[&str]) -> Vec<i64> {
    let root = storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let quality = storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: music_quality_profile(),
            created_at: at(1),
        })
        .await
        .expect("quality");
    let mut ids = Vec::new();
    for name in names {
        let artist = storage
            .artists()
            .create(&cider_storage::NewArtist {
                mb_id: None,
                name: (*name).to_owned(),
                sort_name: (*name).to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: 1,
                quality_profile_id: quality.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("artist");
        ids.push(artist.id);
    }
    ids
}

async fn seed_missing_artists(storage: &Storage, artists: &[(&str, u32)]) -> Vec<i64> {
    let names: Vec<&str> = artists.iter().map(|(name, _)| *name).collect();
    let ids = store_artists(storage, &names).await;
    for (artist_id, (_, missing)) in ids.iter().zip(artists) {
        for _ in 0..*missing {
            store_album(storage, *artist_id, &MISSING_ALBUM).await;
        }
    }
    ids
}

// `id`s from 1, the ids a fresh database gives the artists it stores.
fn library_of(artists: i64) -> FakeArtistLibrary {
    (1..=artists).fold(FakeArtistLibrary::default(), |library, id| {
        library.seed_artist(artist(id))
    })
}

fn by_id(rows: &Value) -> BTreeMap<i64, &Value> {
    rows.as_array()
        .expect("rows")
        .iter()
        .map(|row| (row["id"].as_i64().expect("id"), row))
        .collect()
}

#[tokio::test]
async fn an_artist_list_item_names_its_missing_albums_and_counts_the_held_ones() {
    let library = library_of(2).seed_album_counts(
        1,
        AlbumCounts {
            total: 5,
            monitored: 3,
            held: 2,
            complete: 1,
        },
    );
    let h = harness(Arc::new(library)).await;
    let [first, _] = store_artists(&h.storage, &["Kaskade", "Blu"]).await[..] else {
        panic!("two artists");
    };
    let mut ids = Vec::new();
    for album in [
        ShelfAlbum {
            title: "Redux",
            tracks: 3,
            filed: 1,
            ..MISSING_ALBUM
        },
        ShelfAlbum {
            title: "Bring the Night",
            ..MISSING_ALBUM
        },
        ShelfAlbum {
            title: "Unwatched",
            monitored: false,
            ..MISSING_ALBUM
        },
        ShelfAlbum {
            title: "Whole",
            filed: 1,
            ..MISSING_ALBUM
        },
    ] {
        ids.push(store_album(&h.storage, first, &album).await);
    }

    let (status, body) = h.send("GET", "/api/artists", None).await;

    let read = |id: i64| {
        let artist = by_id(&body)[&id];
        json!([
            artist["held_album_count"],
            artist["complete_album_count"],
            artist["missing_albums"],
        ])
    };
    assert_eq!(
        (
            StatusCode::OK,
            json!([2, 1, [
                { "id": ids[1], "title": "Bring the Night", "missing_tracks": 1 },
                { "id": ids[0], "title": "Redux", "missing_tracks": 2 },
            ]]),
            json!([0, 0, []]),
        ),
        (status, read(1), read(2)),
        "the monitored albums missing a track are named by title with how many each misses",
    );
    h.close().await;
}

#[tokio::test]
async fn an_artist_list_item_is_missing_upcoming_or_available_by_its_monitored_albums() {
    let complete = ShelfAlbum {
        title: "Complete",
        tracks: 2,
        filed: 2,
        ..MISSING_ALBUM
    };
    let shelves = [
        ("missing", vec![complete.clone(), MISSING_ALBUM]),
        (
            "upcoming",
            vec![
                complete.clone(),
                ShelfAlbum {
                    title: "Announced",
                    released_at: Some(at(4_102_444_800)),
                    ..MISSING_ALBUM
                },
            ],
        ),
        (
            "upcoming",
            vec![ShelfAlbum {
                title: "Trackless",
                tracks: 0,
                ..MISSING_ALBUM
            }],
        ),
        (
            "available",
            vec![
                complete,
                ShelfAlbum {
                    title: "Unwatched",
                    monitored: false,
                    ..MISSING_ALBUM
                },
                ShelfAlbum {
                    title: "Only an optional track missing",
                    tracks: 2,
                    filed: 1,
                    optional: 1,
                    ..MISSING_ALBUM
                },
            ],
        ),
    ];
    let h = harness(Arc::new(library_of(4))).await;
    let ids = store_artists(&h.storage, &["A", "B", "C", "D"]).await;
    for (artist_id, (_, albums)) in ids.iter().zip(&shelves) {
        for album in albums {
            store_album(&h.storage, *artist_id, album).await;
        }
    }

    let (status, body) = h.send("GET", "/api/artists", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            shelves.iter().map(|(state, _)| *state).collect::<Vec<_>>(),
        ),
        (
            status,
            by_id(&body)
                .values()
                .map(|artist| artist["state"].as_str().expect("state"))
                .collect::<Vec<_>>(),
        ),
    );
    h.close().await;
}

#[tokio::test]
async fn an_album_of_only_optional_tracks_all_on_disk_reads_available_with_its_real_count() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let artists = store_artists(&h.storage, &["Extras"]).await;
    store_album(
        &h.storage,
        artists[0],
        &ShelfAlbum {
            tracks: 3,
            filed: 3,
            optional: 3,
            ..MISSING_ALBUM
        },
    )
    .await;

    let (status, body) = h.send("GET", "/api/albums", None).await;

    assert_eq!(
        (StatusCode::OK, json!(["available", 3, 3])),
        (
            status,
            json!([
                body[0]["state"],
                body[0]["have_track_count"],
                body[0]["track_count"],
            ]),
        ),
    );
    h.close().await;
}

#[tokio::test]
async fn an_artist_detail_names_the_release_types_its_profile_brings() {
    let unlinked = Artist {
        mb_id: None,
        ..artist(2)
    };
    let library = FakeArtistLibrary::default()
        .seed_detail(bare_detail(artist(1)))
        .seed_detail(bare_detail(unlinked));
    let h = harness(Arc::new(library)).await;
    let profile = h
        .storage
        .metadata_profiles()
        .by_id(1)
        .await
        .expect("profile")
        .expect("a seeded profile");

    let (_, linked) = h.send("GET", "/api/artists/1", None).await;
    let (_, unlinked) = h.send("GET", "/api/artists/2", None).await;

    assert_eq!(
        (
            json!(
                profile
                    .allowed_release_types
                    .into_iter()
                    .map(ReleaseType::as_str)
                    .collect::<Vec<_>>()
            ),
            json!([]),
        ),
        (
            linked["new_release_types"].clone(),
            unlinked["new_release_types"].clone(),
        ),
        "an artist with no MusicBrainz id is never re-checked, so it brings nothing new",
    );
    h.close().await;
}

async fn next_progress(frames: &mut Receiver<ServerEvent>) -> Value {
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), frames.recv())
            .await
            .expect("a frame in time")
            .expect("the hub is open");
        if let cider_api::ws::ServerEvent::MissingSearchProgress(progress) = event {
            return serde_json::to_value(progress).expect("json");
        }
    }
}

fn progress(done: u32, total: u32, searched: u32, errored: u32) -> Value {
    json!({
        "artists_total": total,
        "artists_done": done,
        "tally": {
            "considered": searched, "grabbed": searched, "rejected": 0, "errored": errored,
            "unmatched": 0, "unreached": 2 * searched,
        },
    })
}

#[tokio::test]
async fn search_all_missing_walks_most_missing_first_and_reports_each_artist() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_artist(artist(2))
            .seed_artist(artist(3)),
    );
    let h = harness(Arc::clone(&library)).await;
    let ids = seed_missing_artists(&h.storage, &[("Blu", 1), ("Sun Ra", 3), ("Complete", 0)]).await;
    assert_eq!(vec![1, 2, 3], ids, "the stored ids match the fake's");
    let mut frames = h.hub.subscribe();

    let (status, body) = h.send("POST", "/api/albums/search-missing", None).await;
    let sent = vec![
        next_progress(&mut frames).await,
        next_progress(&mut frames).await,
        next_progress(&mut frames).await,
    ];

    let stamps: Vec<bool> = {
        let mut stamps = Vec::new();
        for id in &ids {
            let artist = h
                .storage
                .artists()
                .by_id(*id)
                .await
                .expect("artist")
                .expect("row");
            stamps.push(artist.last_search_at.is_some());
            stamps.push(
                !h.storage
                    .albums()
                    .last_searched(*id)
                    .await
                    .expect("albums")
                    .is_empty(),
            );
        }
        stamps
    };
    assert_eq!(
        (
            (StatusCode::ACCEPTED, progress(0, 2, 0, 0)),
            vec![
                progress(0, 2, 0, 0),
                progress(1, 2, 1, 0),
                progress(2, 2, 2, 0)
            ],
            vec![2, 1],
            vec![false; 6],
        ),
        ((status, body), sent, library.missing_calls(), stamps),
        "most missing first; one frame at the start and one per artist; no stamp written",
    );
    h.close().await;
}

async fn start_download(h: &Harness, album_id: i64) {
    h.storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("abc".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            ..cider_storage::test_util::new_grab("rid", "Blu - Missing", 1_000)
        })
        .await
        .expect("grab");
    h.hub.publish_client_queue(
        1,
        ClientQueue::answering(vec![QueueItemView {
            id: "abc".to_owned(),
            client_id: 1,
            name: "Blu - Missing".to_owned(),
            client: "slskd".to_owned(),
            category: String::new(),
            progress: 0.5,
            state: QueueStateView::Downloading,
            size_bytes: 1_000,
            downloaded_bytes: 500,
            speed_bytes_per_sec: 250,
            eta_secs: None,
            save_path: "/dl".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }]),
    );
}

#[tokio::test]
async fn an_artist_reads_downloading_while_an_unmonitored_album_of_theirs_downloads() {
    let h = harness(Arc::new(library_of(2))).await;
    let ids = store_artists(&h.storage, &["Blu", "Sun Ra"]).await;
    let unmonitored = ShelfAlbum {
        monitored: false,
        ..MISSING_ALBUM
    };
    let downloading = store_album(&h.storage, ids[0], &unmonitored).await;
    store_album(&h.storage, ids[1], &unmonitored).await;
    start_download(&h, downloading).await;

    let (_, artists) = h.send("GET", "/api/artists", None).await;

    assert_eq!(
        vec![json!("downloading"), json!("available")],
        by_id(&artists)
            .into_values()
            .map(|artist| artist["state"].clone())
            .collect::<Vec<_>>(),
    );
    h.close().await;
}

#[tokio::test]
async fn search_all_walks_no_artist_whose_missing_album_is_downloading() {
    let library = Arc::new(library_of(2));
    let h = harness(Arc::clone(&library)).await;
    let ids = store_artists(&h.storage, &["Blu", "Sun Ra"]).await;
    let downloading = store_album(&h.storage, ids[0], &MISSING_ALBUM).await;
    store_album(&h.storage, ids[1], &MISSING_ALBUM).await;
    start_download(&h, downloading).await;
    let mut frames = h.hub.subscribe();

    let (status, body) = h.send("POST", "/api/albums/search-missing", None).await;
    next_progress(&mut frames).await;
    next_progress(&mut frames).await;

    assert_eq!(
        (StatusCode::ACCEPTED, progress(0, 1, 0, 0), vec![ids[1]]),
        (status, body, library.missing_calls()),
    );
    h.close().await;
}

#[tokio::test]
async fn a_second_search_all_while_one_runs_is_refused() {
    let gate = Arc::new(Semaphore::new(0));
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .gate_missing_searches(Arc::clone(&gate)),
    );
    let h = harness(Arc::clone(&library)).await;
    seed_missing_artists(&h.storage, &[("Blu", 1)]).await;
    let mut frames = h.hub.subscribe();

    let (first, _) = h.send("POST", "/api/albums/search-missing", None).await;
    next_progress(&mut frames).await;
    let (second, refusal) = h.send("POST", "/api/albums/search-missing", None).await;
    gate.add_permits(1);
    let ended = next_progress(&mut frames).await;
    gate.add_permits(1);
    let (again, _) = h.send("POST", "/api/albums/search-missing", None).await;

    assert_eq!(
        (
            StatusCode::ACCEPTED,
            StatusCode::CONFLICT,
            Some(json!("conflict")),
            progress(1, 1, 1, 0),
            StatusCode::ACCEPTED,
        ),
        (first, second, refusal.get("code").cloned(), ended, again),
        "a start while a run goes is a 409, and once it ends a new run starts",
    );
    h.close().await;
}

#[tokio::test]
async fn search_all_counts_an_artists_failed_search_and_goes_on() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_artist(artist(2))
            .fail_missing_search_of(2),
    );
    let h = harness(Arc::clone(&library)).await;
    seed_missing_artists(&h.storage, &[("Blu", 1), ("Sun Ra", 3)]).await;
    let mut frames = h.hub.subscribe();

    let (status, _) = h.send("POST", "/api/albums/search-missing", None).await;
    next_progress(&mut frames).await;
    let after_failure = next_progress(&mut frames).await;
    let last = next_progress(&mut frames).await;

    assert_eq!(
        (
            StatusCode::ACCEPTED,
            progress(1, 2, 0, 1),
            progress(2, 2, 1, 1)
        ),
        (status, after_failure, last),
        "the failed artist counts errored 1 and the next artist is still searched",
    );
    h.close().await;
}

#[tokio::test]
async fn search_all_with_nothing_missing_is_over_at_once() {
    let h = harness(Arc::new(
        FakeArtistLibrary::default().seed_artist(artist(1)),
    ))
    .await;
    seed_missing_artists(&h.storage, &[("Complete", 0)]).await;
    let mut frames = h.hub.subscribe();

    let (status, body) = h.send("POST", "/api/albums/search-missing", None).await;
    let frame = next_progress(&mut frames).await;
    let (again, _) = h.send("POST", "/api/albums/search-missing", None).await;

    assert_eq!(
        (
            StatusCode::ACCEPTED,
            progress(0, 0, 0, 0),
            progress(0, 0, 0, 0),
            StatusCode::ACCEPTED,
        ),
        (status, body, frame, again),
        "a walk over no artist is over at its start and holds no run slot",
    );
    h.close().await;
}

#[tokio::test]
async fn search_all_is_503_while_music_is_disabled() {
    let h = harness_disabled().await;
    let (status, _body) = h.send("POST", "/api/albums/search-missing", None).await;
    assert_eq!(
        StatusCode::SERVICE_UNAVAILABLE,
        status,
        "Search all is a 503 while music is disabled"
    );
    h.close().await;
}

#[tokio::test]
async fn album_grab_pushes_release_and_returns_201_with_handle() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(Arc::clone(&library)).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "Pink.Floyd.Animals.FLAC",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    assert_eq!(
        "handle-rid",
        body["external_id"].as_str().expect("external_id"),
    );
    let grabbed = library.grabbed();
    assert_eq!(1, grabbed.len(), "exactly one release grabbed");
    assert_eq!("rid", grabbed[0].release_id);
    h.close().await;
}

#[tokio::test]
async fn album_grab_of_a_pack_badged_release_grabs_it_as_a_pack() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(Arc::clone(&library)).await;
    for pack in [Some(true), Some(false), None] {
        let mut body = json!({
            "release_id": "rid",
            "title": "Pink Floyd Discography",
            "download_url": "magnet:?xt=urn:btih:rid"
        });
        if let Some(pack) = pack {
            body["pack"] = json!(pack);
        }
        let (status, _) = h
            .send("POST", "/api/artists/1/albums/5/grab", Some(body))
            .await;
        assert_eq!(StatusCode::CREATED, status);
    }
    assert_eq!(
        vec![
            ReleaseOrigin::PackFallback,
            ReleaseOrigin::AlbumSearch,
            ReleaseOrigin::AlbumSearch,
        ],
        library.grab_origins(),
    );
    h.close().await;
}

// One status and one body for "no accepting client" on every grab route.
#[tokio::test]
async fn no_accepting_client_is_a_400_on_every_grab_route() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_album(1, 5, album(5, 1, ReleaseType::Album, true))
            .seed_error(ImportError::NoCapableClient {
                detail: no_accepting_client_detail(),
            }),
    );
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "Pink.Floyd.Animals.FLAC",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(
        StatusCode::BAD_REQUEST,
        status,
        "a release no client accepts is a 400",
    );
    assert_eq!(
        no_accepting_client_detail(),
        body["message"].as_str().expect("message"),
        "the 400 names the client the release needs",
    );
    h.close().await;
}

#[tokio::test]
async fn a_copy_already_downloading_for_the_album_is_a_409_naming_why() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_album(1, 5, album(5, 1, ReleaseType::Album, true))
            .seed_error(ImportError::AlreadyDownloading),
    );
    let h = harness(library).await;
    let (status, body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "Pink.Floyd.Animals.FLAC",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(
        (
            StatusCode::CONFLICT,
            "this copy is already downloading for this title; search again once it has finished \
             or failed"
        ),
        (status, body["message"].as_str().expect("message")),
        "a copy already downloading for the album answers 409 saying why",
    );
    h.close().await;
}

// The text every grab route answers when no enabled download client accepts the release: here, a magnet with no qBittorrent client enabled.
fn no_accepting_client_detail() -> String {
    cider_search::unserviceable_release_message(
        &cider_search::parse_release_url("magnet:?xt=urn:btih:rid").expect("a magnet"),
    )
}

#[tokio::test]
async fn album_grab_rejects_unknown_field_with_400() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(Arc::clone(&library)).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "Pink.Floyd.Animals.FLAC",
                "download_url": "magnet:?xt=urn:btih:rid",
                "surprise": "unexpected"
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(
        library.grabbed().is_empty(),
        "a rejected body grabs nothing"
    );
    h.close().await;
}

#[tokio::test]
async fn album_grab_rejects_non_torrent_download_url_with_400() {
    let library = Arc::new(FakeArtistLibrary::default().seed_album(
        1,
        5,
        album(5, 1, ReleaseType::Album, true),
    ));
    let h = harness(Arc::clone(&library)).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "Pink.Floyd.Animals.FLAC",
                "download_url": "ftp://evil.example/payload"
            })),
        )
        .await;
    assert_eq!(StatusCode::BAD_REQUEST, status);
    assert!(library.grabbed().is_empty(), "a rejected url grabs nothing");
    h.close().await;
}

#[tokio::test]
async fn album_grab_for_an_unknown_album_is_404() {
    // No album seeded under (1, 5) → a clean not-found, not a cross-artist grab.
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(Arc::clone(&library)).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "x",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(StatusCode::NOT_FOUND, status);
    assert!(library.grabbed().is_empty(), "nothing grabbed on a 404");
    h.close().await;
}

#[tokio::test]
async fn album_grab_with_provider_unconfigured_is_503() {
    let h = harness_disabled().await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/artists/1/albums/5/grab",
            Some(json!({
                "release_id": "rid",
                "title": "x",
                "download_url": "magnet:?xt=urn:btih:rid"
            })),
        )
        .await;
    assert_eq!(StatusCode::SERVICE_UNAVAILABLE, status);
    h.close().await;
}

#[tokio::test]
async fn artist_history_returns_rows() {
    let library = Arc::new(
        FakeArtistLibrary::default()
            .seed_artist(artist(1))
            .seed_history(
                1,
                vec![TrackHistory {
                    id: 9,
                    track_id: 4,
                    kind: cider_core::TrackHistoryKind::Imported,
                    release_title: Some("Animals FLAC".to_owned()),
                    created_at: at(50),
                }],
            ),
    );
    let h = harness(library).await;
    let (status, body) = h.send("GET", "/api/artists/1/history", None).await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("imported", body[0]["event"].as_str().expect("event"));
    h.close().await;
}

#[tokio::test]
async fn deleting_each_seeded_profile_is_blocked_rows_intact() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    for id in [1, 2, 3] {
        let (status, _body) = h
            .send("DELETE", &format!("/api/metadata-profiles/{id}"), None)
            .await;
        assert!(
            status == StatusCode::CONFLICT || status == StatusCode::FORBIDDEN,
            "deleting seeded profile {id} must be blocked (got {status})",
        );
    }
    let rows = h.storage.metadata_profiles().list().await.expect("list");
    assert!(rows.len() >= 3, "the three seeded profiles must remain");
    h.close().await;
}

#[tokio::test]
async fn patching_a_seeded_profile_succeeds() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    // Edit the Standard profile's allowed set, keeping its kind.
    let (status, body) = h
        .send(
            "PATCH",
            "/api/metadata-profiles/1",
            Some(json!({
                "name": "Standard (edited)",
                "kind": "Standard",
                "allowed_release_types": ["Album", "Ep", "Single"]
            })),
        )
        .await;
    assert_eq!(StatusCode::OK, status);
    assert_eq!("Standard (edited)", body["name"].as_str().expect("name"));
    assert_eq!(
        json!(["Album", "Ep", "Single"]),
        body["allowed_release_types"],
    );
    h.close().await;
}

#[tokio::test]
async fn patching_kind_on_a_seeded_profile_is_rejected() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    // Try to change the Standard profile (id 1) to kind None.
    let (status, _body) = h
        .send(
            "PATCH",
            "/api/metadata-profiles/1",
            Some(json!({
                "name": "Standard",
                "kind": "None",
                "allowed_release_types": []
            })),
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "a kind change on a seeded profile must be rejected",
    );
    h.close().await;
}

#[tokio::test]
async fn create_edit_list_round_trips_allowed_release_types() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, created) = h
        .send(
            "POST",
            "/api/metadata-profiles",
            Some(json!({
                "name": "Custom",
                "kind": "Standard",
                "allowed_release_types": ["Album", "Live"]
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = created["id"].as_i64().expect("id");
    assert!(!created["seeded"].as_bool().expect("seeded"));

    let (status, _body) = h
        .send(
            "PATCH",
            &format!("/api/metadata-profiles/{id}"),
            Some(json!({
                "name": "Custom v2",
                "kind": "Compilations",
                "allowed_release_types": ["Album", "Ep", "Compilation"]
            })),
        )
        .await;
    assert_eq!(StatusCode::OK, status);

    let (status, list) = h.send("GET", "/api/metadata-profiles", None).await;
    assert_eq!(StatusCode::OK, status);
    let found = list
        .as_array()
        .expect("array")
        .iter()
        .find(|p| p["id"].as_i64() == Some(id))
        .expect("custom profile present");
    assert_eq!("Custom v2", found["name"].as_str().expect("name"));
    assert_eq!(
        json!(["Album", "Ep", "Compilation"]),
        found["allowed_release_types"],
    );
    h.close().await;
}

#[tokio::test]
async fn create_with_invalid_release_type_string_is_422() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, _body) = h
        .send(
            "POST",
            "/api/metadata-profiles",
            Some(json!({
                "name": "Bad",
                "kind": "Standard",
                "allowed_release_types": ["Album", "Bogus"]
            })),
        )
        .await;
    assert_eq!(StatusCode::UNPROCESSABLE_ENTITY, status);
    h.close().await;
}

#[tokio::test]
async fn deleting_an_unused_custom_profile_is_204() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (status, created) = h
        .send(
            "POST",
            "/api/metadata-profiles",
            Some(json!({
                "name": "Disposable",
                "kind": "Standard",
                "allowed_release_types": ["Album"]
            })),
        )
        .await;
    assert_eq!(StatusCode::CREATED, status);
    let id = created["id"].as_i64().expect("id");
    let (status, _body) = h
        .send("DELETE", &format!("/api/metadata-profiles/{id}"), None)
        .await;
    assert_eq!(StatusCode::NO_CONTENT, status);
    h.close().await;
}

#[tokio::test]
async fn deleting_a_custom_profile_referenced_by_an_artist_is_409_not_500() {
    let h = harness(Arc::new(FakeArtistLibrary::default())).await;
    let (_status, created) = h
        .send(
            "POST",
            "/api/metadata-profiles",
            Some(json!({
                "name": "InUse",
                "kind": "Standard",
                "allowed_release_types": ["Album"]
            })),
        )
        .await;
    let profile_id = created["id"].as_i64().expect("id");
    // Seed a root + quality profile + an artist that references the custom
    // metadata profile, directly through storage (the FK RESTRICT is what we
    // exercise).
    let root = h
        .storage
        .root_folders()
        .create(&cider_storage::NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let quality = h
        .storage
        .quality_profiles()
        .create(&cider_storage::NewQualityProfile {
            profile: music_quality_profile(),
            created_at: at(1),
        })
        .await
        .expect("quality");
    h.storage
        .artists()
        .create(&cider_storage::NewArtist {
            mb_id: Some(mb_id()),
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: profile_id,
            quality_profile_id: quality.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist");

    let (status, _body) = h
        .send(
            "DELETE",
            &format!("/api/metadata-profiles/{profile_id}"),
            None,
        )
        .await;
    assert_eq!(
        StatusCode::CONFLICT,
        status,
        "deleting a profile an artist references must be a 409, not a bubbled 500",
    );
    h.close().await;
}

fn music_quality_profile() -> cider_core::QualityProfile {
    use cider_core::QualityTier;
    cider_core::QualityProfile {
        name: "Music HQ".to_owned(),
        media_type: MediaType::Music,
        allowed: std::collections::BTreeSet::from([QualityTier::Flac]),
        preferred_order: vec![QualityTier::Flac],
        upgrade_allowed: false,
        cutoff: QualityTier::Flac,
        language: cider_core::ProfileLanguage::Any,
    }
}

fn listed_file(index: usize, placement: Placement) -> DownloadFile {
    DownloadFile {
        index,
        name: format!("CD1/0{index} Dogs.flac"),
        size_bytes: 1_024,
        token: format!("token-{index}"),
        title: Some("Dogs".to_owned()),
        disc: 1,
        track: Some(2),
        placement,
    }
}

#[tokio::test]
async fn manual_import_downloads_list_the_albums_readable_downloads() {
    let library = Arc::new(FakeArtistLibrary::default().seed_manual_downloads(vec![
        ManualImportDownload {
            grab_id: 9,
            release_title: "Pink Floyd - Animals (Instrumentals)".to_owned(),
            client: "slskd".to_owned(),
            grabbed_at: 1_000,
            file_count: 48,
            size_bytes: 1_551_519_614,
        },
        ManualImportDownload {
            grab_id: 4,
            release_title: "Pink Floyd - Animals".to_owned(),
            client: "qBittorrent".to_owned(),
            grabbed_at: 500,
            file_count: 16,
            size_bytes: 518_313_862,
        },
    ]));
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h.send("GET", "/api/albums/5/manual-import", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([
                {"grab_id": 9, "release_title": "Pink Floyd - Animals (Instrumentals)",
                 "client": "slskd", "grabbed_at": 1_000,
                 "file_count": 48, "size_bytes": 1_551_519_614u64},
                {"grab_id": 4, "release_title": "Pink Floyd - Animals",
                 "client": "qBittorrent", "grabbed_at": 500,
                 "file_count": 16, "size_bytes": 518_313_862},
            ]),
        ),
        (status, body),
        "each download names its grab, its client, when it was grabbed, and its file count \
         and size",
    );
    h.close().await;
}

#[tokio::test]
async fn manual_import_files_list_each_file_with_the_matchers_view() {
    let library = Arc::new(FakeArtistLibrary::default().seed_manual_files(vec![
        listed_file(
            0,
            Placement::Fills {
                track_id: 31,
                by: FoundBy::Title,
            },
        ),
        listed_file(1, Placement::AlsoFits { track_id: 31 }),
        listed_file(2, Placement::Keeps { track_id: 30 }),
        listed_file(3, Placement::Unplaced(RefusalReason::TitleDisagrees)),
    ]));
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h.send("GET", "/api/albums/5/manual-import/9", None).await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([
                {"index": 0, "token": "token-0", "name": "CD1/00 Dogs.flac", "size_bytes": 1_024,
                 "title": "Dogs", "disc": 1, "track": 2,
                 "placement": {"kind": "fills", "track_id": 31, "by": "title"}},
                {"index": 1, "token": "token-1", "name": "CD1/01 Dogs.flac", "size_bytes": 1_024,
                 "title": "Dogs", "disc": 1, "track": 2,
                 "placement": {"kind": "also_fits", "track_id": 31}},
                {"index": 2, "token": "token-2", "name": "CD1/02 Dogs.flac", "size_bytes": 1_024,
                 "title": "Dogs", "disc": 1, "track": 2,
                 "placement": {"kind": "keeps", "track_id": 30}},
                {"index": 3, "token": "token-3", "name": "CD1/03 Dogs.flac", "size_bytes": 1_024,
                 "title": "Dogs", "disc": 1, "track": 2,
                 "placement": {"kind": "unplaced", "reason": "title_disagrees"}},
            ]),
        ),
        (status, body),
        "a file carries its token and where the matcher places it: the one proposed for an \
         empty track and by what, another fitting it, one whose track keeps its file, or why \
         none fits",
    );
    h.close().await;
}

#[tokio::test]
async fn a_manual_import_passes_the_mapping_through_and_reports_each_file() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(Arc::clone(&library)).await;

    let (status, body) = h
        .send(
            "POST",
            "/api/albums/5/manual-import/9",
            Some(json!({"files": [{"index": 1, "token": "token-1", "track_id": 32}]})),
        )
        .await;

    assert_eq!(
        (
            StatusCode::OK,
            json!([{"index": 1, "track_id": 32, "outcome": "imported"}]),
            Some((
                5,
                9,
                vec![FileMapping {
                    index: 1,
                    token: "token-1".to_owned(),
                    track_id: 32,
                }],
            )),
        ),
        (status, body, library.last_manual_import()),
        "the album, grab and mapping reach the port, and each file's outcome comes back",
    );
    h.close().await;
}

// The `library.update` frames a manual import publishes, by what its files came
// to: a file that landed or was recorded in place changes its album's artist;
// one that touched nothing publishes nothing.
#[tokio::test]
async fn a_manual_import_publishes_a_changed_frame_for_the_album_s_artist_by_outcome() {
    let cases = [
        (MappedOutcome::Imported, true),
        (MappedOutcome::AlreadyLanded, true),
        (MappedOutcome::Occupied, false),
        (MappedOutcome::Conflict, false),
    ];
    let mut seen = Vec::new();
    for (outcome, _) in cases {
        let library = Arc::new(FakeArtistLibrary::default().seed_manual_outcome(outcome));
        let h = harness(Arc::clone(&library)).await;
        let artist_id = seed_music_artist(&h.storage).await;
        let mut album_ids = Vec::new();
        for title in ["Meddle", "Animals"] {
            let album = h
                .storage
                .albums()
                .create(&cider_storage::NewAlbum {
                    artist_id,
                    mb_id: None,
                    title: title.to_owned(),
                    release_type: ReleaseType::Album,
                    released_at: Some(at(1_000)),
                    monitored: true,
                })
                .await
                .expect("album");
            album_ids.push(album.id);
        }
        let album_id = album_ids[1];
        assert_ne!(
            album_id, artist_id,
            "precondition: the album and its artist have different ids",
        );
        let mut frames = h.hub.subscribe();

        let (status, _body) = h
            .send(
                "POST",
                &format!("/api/albums/{album_id}/manual-import/9"),
                Some(json!({"files": [{"index": 1, "token": "token-1", "track_id": 32}]})),
            )
            .await;

        let frame = frames
            .try_recv()
            .ok()
            .map(|event| serde_json::to_value(event).expect("frame json"));
        seen.push((
            outcome,
            status,
            frame
                == Some(json!({
                    "type": "library.update",
                    "payload": {"media_type": "music", "action": "changed", "id": artist_id},
                })),
            frames.try_recv().is_err(),
        ));
        h.close().await;
    }

    assert_eq!(
        cases
            .iter()
            .map(|&(outcome, publishes)| (outcome, StatusCode::OK, publishes, true))
            .collect::<Vec<_>>(),
        seen,
        "an import that landed or recorded a file names the album's artist in one changed \
         frame; one that touched nothing publishes none",
    );
}

#[tokio::test]
async fn a_manual_import_with_no_file_never_reaches_the_port() {
    let library = Arc::new(FakeArtistLibrary::default());
    let h = harness(Arc::clone(&library)).await;

    let (status, _body) = h
        .send(
            "POST",
            "/api/albums/5/manual-import/9",
            Some(json!({"files": []})),
        )
        .await;

    assert_eq!(
        (StatusCode::BAD_REQUEST, None),
        (status, library.last_manual_import()),
        "an empty mapping is a 400 before the orchestration runs",
    );
    h.close().await;
}

#[tokio::test]
async fn manual_import_failures_map_to_their_statuses() {
    type Case = (fn() -> ImportError, &'static str, &'static str, StatusCode);
    let cases: [Case; 5] = [
        (
            || ImportError::AlbumNotFound { id: 5 },
            "GET",
            "/api/albums/5/manual-import",
            StatusCode::NOT_FOUND,
        ),
        (
            || ImportError::DownloadItemNotFound {
                external_id: "slsk://peer/Animals".to_owned(),
            },
            "GET",
            "/api/albums/5/manual-import/9",
            StatusCode::NOT_FOUND,
        ),
        (
            || ImportError::DownloadRefused {
                detail: "the download is a symbolic link".to_owned(),
            },
            "GET",
            "/api/albums/5/manual-import/9",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            || ImportError::DownloadFilesChanged {
                external_id: "hash".to_owned(),
            },
            "POST",
            "/api/albums/5/manual-import/9",
            StatusCode::CONFLICT,
        ),
        (
            || ImportError::InvalidReference {
                kind: "manual import",
                detail: "track 7 is not on album 5".to_owned(),
            },
            "POST",
            "/api/albums/5/manual-import/9",
            StatusCode::BAD_REQUEST,
        ),
    ];
    let mut statuses = Vec::new();
    for (error, method, uri, _expected) in &cases {
        let h = harness(Arc::new(FakeArtistLibrary::default().seed_error(error()))).await;
        let body = (*method == "POST")
            .then(|| json!({"files": [{"index": 0, "token": "token-0", "track_id": 7}]}));
        statuses.push(h.send(method, uri, body).await.0);
        h.close().await;
    }

    assert_eq!(
        cases.iter().map(|case| case.3).collect::<Vec<_>>(),
        statuses,
        "an unknown album or download is 404, a download cider will not read 422, a stale \
         listing 409 and a bad mapping 400",
    );
}
