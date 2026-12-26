use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use cider_core::{
    MediaType, QualityProfile, QualityTier, ReleaseType, TrackHistoryKind, TrackerKind,
};
use cider_download::{
    ClientEndpoint, DownloadClient, DownloadClientId, DownloadClientKind, DownloadError,
    DownloadHandle, EnqueueRequest, FinishedOutput, NetworkSession, QueueItem,
};
use cider_events::{BusConfig, EventBus};
use cider_search::ClientRouter;
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{NewAlbum, NewArtist, NewTrack, Storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::{EMPTY_FEED, FeedItem, feed, mount_search, torznab_item};
use jiff::Timestamp;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::acquire::test_support::dialling_cache;
use crate::acquire::{ClientList, StoredClients};
use crate::music::test::{ALBUM_RG, ARTIST_MBID, collaborators_with};

use super::MusicCollaborators;

mod album_held;
mod album_lengths;
mod artist_packs;
mod client_routing;
mod failed_grabs;
mod item;
mod item_sources;
mod loop_grabs;
mod release_identity;
mod search_budget;
mod search_cadence;
mod search_missing;
mod search_outcomes;
mod soulseek;
mod wanted_gate;

fn qbit_router<D>(client: &D) -> Arc<dyn ClientRouter>
where
    D: DownloadClient + Clone + 'static,
{
    Arc::new(ClientList::qbittorrent(1, client.clone()))
}

fn one_client<D>(kind: DownloadClientKind, client: &D) -> Arc<dyn ClientRouter>
where
    D: DownloadClient + Clone + 'static,
{
    Arc::new(ClientList::one(1, kind, client.clone()))
}

fn no_clients() -> Arc<dyn ClientRouter> {
    Arc::new(ClientList(Vec::new()))
}

fn stored_clients(storage: &Storage) -> Arc<dyn ClientRouter> {
    Arc::new(StoredClients::new(storage.clone(), dialling_cache()))
}

// A FLAC release title that parses inside the seeded music profile.
const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
const RELEASE_MAGNET: &str = "magnet:?xt=urn:btih:animalsdeadbeefcafef00dba5eba11feedfaced0";

fn music_profile() -> QualityProfile {
    // Mirrors the seeded "High Quality" music profile (migration 0035): the
    // scorer classifies an audio release from its codec, so a real FLAC
    // release lands on `QualityTier::Flac` and survives `search_targeted_diagnosed`'s
    // disqualification filter without the profile having to allow `Unknown`.
    QualityProfile {
        upgrade_allowed: false,
        ..test_util::quality_profile(
            "Music HQ",
            MediaType::Music,
            &[
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
            ],
            QualityTier::Flac,
        )
    }
}

async fn seed_artist_album_tracks(storage: &Storage, track_count: u16) -> (i64, i64, Vec<i64>) {
    seed_artist_album_tracks_released(storage, track_count, Some(at(100))).await
}

async fn seed_artist_album_tracks_released(
    storage: &Storage,
    track_count: u16,
    released_at: Option<Timestamp>,
) -> (i64, i64, Vec<i64>) {
    let titles: Vec<String> = (1..=track_count)
        .map(|number| format!("Track {number}"))
        .collect();
    seed_album_with_titles(storage, "Pink Floyd", "Animals", &titles, released_at).await
}

async fn seed_album_with_titles(
    storage: &Storage,
    artist: &str,
    album: &str,
    track_titles: &[String],
    released_at: Option<Timestamp>,
) -> (i64, i64, Vec<i64>) {
    seed_album_under(storage, "/music", artist, album, track_titles, released_at).await
}

async fn seed_album_under(
    storage: &Storage,
    root: &str,
    artist: &str,
    album: &str,
    track_titles: &[String],
    released_at: Option<Timestamp>,
) -> (i64, i64, Vec<i64>) {
    let placement = Placement::seed(storage, root, music_profile()).await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(cider_core::MbId::try_from(ARTIST_MBID).expect("mbid")),
            added_at: at(2),
            ..test_util::new_artist(artist, placement, metadata)
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(cider_core::MbId::try_from(ALBUM_RG).expect("rg mbid")),
            title: album.to_owned(),
            release_type: ReleaseType::Album,
            released_at,
            monitored: true,
        })
        .await
        .expect("album");
    let mut track_ids = Vec::new();
    for (number, title) in (1..).zip(track_titles) {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: title.clone(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        track_ids.push(track.id);
    }
    (artist.id, album.id, track_ids)
}

async fn seed_download_client(storage: &Storage) {
    storage
        .download_clients()
        .create(&test_util::new_download_client(
            "qbit",
            DownloadClientKind::Qbittorrent,
            "http://127.0.0.1:8080",
        ))
        .await
        .expect("download client");
}

async fn seed_indexer(storage: &Storage, name: &str, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            name,
            TrackerKind::Torznab,
            &format!("{}/api", server.uri()),
            &[3040],
        ))
        .await
        .expect("indexer");
}

fn quiet_collaborators(storage: &Storage) -> Arc<MusicCollaborators> {
    let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
    Arc::new(collaborators_with(
        storage,
        cider_test_support::FakeMusicMetadataProvider::new(),
        Arc::new(bus),
        dialling_cache(),
    ))
}

async fn grabbed_track_rows(storage: &Storage, track_id: i64) -> usize {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == TrackHistoryKind::Grabbed)
        .count()
}

async fn failed_track_rows(storage: &Storage, track_id: i64) -> usize {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .iter()
        .filter(|row| row.kind == TrackHistoryKind::Failed)
        .count()
}

async fn blocklisted_titles(storage: &Storage) -> Vec<Option<String>> {
    storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist reads")
        .into_iter()
        .map(|entry| entry.title)
        .collect()
}

#[derive(Clone)]
struct RefusesEveryGrab {
    inner: FakeDownloadClient,
    refusal: fn() -> DownloadError,
}

impl RefusesEveryGrab {
    fn new(refusal: fn() -> DownloadError) -> Self {
        Self {
            inner: FakeDownloadClient::new(),
            refusal,
        }
    }
}

#[async_trait]
impl DownloadClient for RefusesEveryGrab {
    fn id(&self) -> DownloadClientId {
        self.inner.id()
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn endpoint(&self) -> ClientEndpoint {
        self.inner.endpoint()
    }

    async fn enqueue(&self, _request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
        Err((self.refusal)())
    }

    async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
        self.inner.queue().await
    }

    async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.inner.pause(handle).await
    }

    async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
        self.inner.resume(handle).await
    }

    async fn remove(
        &self,
        handle: &DownloadHandle,
        delete_files: bool,
    ) -> Result<(), DownloadError> {
        self.inner.remove(handle, delete_files).await
    }

    async fn finished_output(
        &self,
        handle: &DownloadHandle,
    ) -> Result<Option<FinishedOutput>, DownloadError> {
        self.inner.finished_output(handle).await
    }

    async fn health(&self) -> Result<(), DownloadError> {
        self.inner.health().await
    }

    async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
        self.inner.default_save_path().await
    }

    fn network_session(&self) -> Option<&dyn NetworkSession> {
        None
    }
}

// The two audio filenames under it fuzzy-match the seeded album's track titles ("Track 1"/"Track 2"), and both tier FLAC so the matcher's count, format, and fuzzy gates all pass.
const SLSK_PEER: &str = "peerA";
const SLSK_FOLDER: &str = "Music/Pink Floyd - Animals";
// Recomputed here as a literal so the test asserts the grab keyed the folder, never a per-file row.
const SLSK_BATCH_ID: &str = "slsk://peerA/Music%2FPink%20Floyd%20-%20Animals";

fn slsk_search_body() -> serde_json::Value {
    serde_json::json!({
        "id": "search-1",
        "isComplete": true,
        "responses": [{
            "username": SLSK_PEER,
            "hasFreeUploadSlot": true,
            "uploadSpeed": 500_000,
            "queueLength": 0,
            "files": [
                {"filename": format!("{SLSK_FOLDER}/01 Track 1.flac"), "size": 30_000_000, "bitRate": 1000},
                {"filename": format!("{SLSK_FOLDER}/02 Track 2.flac"), "size": 31_000_000, "bitRate": 1000}
            ]
        }]
    })
}

async fn mount_slsk_search(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v0/searches"))
        .respond_with(ResponseTemplate::new(201).set_body_json(slsk_search_body()))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(slsk_search_body()))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/v0/searches/.+$"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

async fn seed_soulseek_indexer(storage: &Storage, server: &MockServer) {
    storage
        .indexers()
        .create(&test_util::new_indexer(
            "slskd",
            TrackerKind::Soulseek,
            &server.uri(),
            &[],
        ))
        .await
        .expect("soulseek indexer");
}

fn build_pack_torrent(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"d4:infod5:filesl");
    for (path, length) in files {
        out.extend_from_slice(format!("d6:lengthi{length}e4:pathl").as_bytes());
        for component in *path {
            out.extend_from_slice(format!("{}:{component}", component.len()).as_bytes());
        }
        out.extend_from_slice(b"ee");
    }
    out.push(b'e');
    out.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
    out.extend_from_slice(b"ee");
    out
}

async fn mount_torrent(server: &MockServer, at_path: &str, bytes: Vec<u8>) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    Mock::given(method("GET"))
        .and(path(at_path))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/x-bittorrent")
                .set_body_bytes(bytes),
        )
        .mount(server)
        .await;
}

fn pack_release(id: &str, url: &str) -> cider_search::ReleaseView {
    cider_search::ReleaseView::from_parts(cider_search::ReleaseViewParts {
        release_id: id.to_owned(),
        title: format!("Pink Floyd Discography {id}"),
        download_url: url.to_owned(),
        protocol: cider_core::ReleaseProtocol::Torrent,
        size_bytes: 1,
        seeders: Some(10),
        leechers: None,
        quality: QualityTier::Flac,
        published_at: 0,
        categories: vec![3040],
        served_by: "primary".to_owned(),
        indexers: vec!["primary".to_owned()],
        score: cider_search::ScoreView {
            total: 1,
            components: std::collections::BTreeMap::new(),
        },
        source_signals: None,
        expected_audio_count: None,
        blocklisted: false,
    })
}

const QUEEN_JAZZ_TRACKS: [&str; 13] = [
    "Mustapha",
    "Fat Bottomed Girls",
    "Jealousy",
    "Bicycle Race",
    "If You Can't Beat Them",
    "Let Me Entertain You",
    "Dead on Time",
    "In Only Seven Days",
    "Dreamer's Ball",
    "Fun It",
    "Leaving Home Ain't Easy",
    "Don't Stop Me Now",
    "More of That Jazz",
];

const ANIMALS_QUERY: &str = "Pink Floyd Animals";
const PINK_FLOYD_QUERY: &str = "Pink Floyd";

fn pink_floyd_discography() -> MusicTorrent<'static> {
    MusicTorrent {
        slug: "discography",
        title: "Pink Floyd - Discography (1967-2014) [FLAC]",
        seeders: 80,
        files: vec![
            "Animals/01 - Track 1.flac".to_owned(),
            "Animals/02 - Track 2.flac".to_owned(),
            "Meddle/01 - Echoes.flac".to_owned(),
        ],
    }
}

async fn serve_empty_searches(
    album_delay: std::time::Duration,
    artist_delay: std::time::Duration,
) -> MockServer {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, ResponseTemplate};

    let indexer = MockServer::start().await;
    for (query, delay) in [
        ("Pink Floyd Animals", album_delay),
        ("Pink Floyd", artist_delay),
    ] {
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .and(query_param("q", query))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(EMPTY_FEED)
                    .set_delay(delay),
            )
            .mount(&indexer)
            .await;
    }
    indexer
}

#[derive(Debug, PartialEq, Eq)]
struct Enqueued {
    count: usize,
    // The fixture slug of the last enqueued `.torrent` (its full URL when it is not one of the served fixtures).
    last: Option<String>,
}

fn grabbed_once(slug: &str) -> Enqueued {
    Enqueued {
        count: 1,
        last: Some(slug.to_owned()),
    }
}

struct MusicTorrent<'fixture> {
    slug: &'fixture str,
    title: &'fixture str,
    seeders: u32,
    files: Vec<String>,
}

struct MusicFixture {
    indexer: MockServer,
    tracker: MockServer,
}

fn numbered_flacs(titles: &[&str]) -> Vec<String> {
    (1..)
        .zip(titles)
        .map(|(number, title): (u8, &&str)| format!("{number:02} - {title}.flac"))
        .chain(["cover.jpg".to_owned()])
        .collect()
}

fn owned_titles(titles: &[&str]) -> Vec<String> {
    titles.iter().map(|title| (*title).to_owned()).collect()
}

async fn serve_music_torrents(torrents: &[MusicTorrent<'_>]) -> MusicFixture {
    serve_music_answers(&[(None, torrents)]).await
}

// A query of `None` answers every search.
async fn serve_music_answers(answers: &[(Option<&str>, &[MusicTorrent<'_>])]) -> MusicFixture {
    let fixture = MusicFixture {
        indexer: MockServer::start().await,
        tracker: MockServer::start().await,
    };
    for (query, torrents) in answers {
        let mut links = Vec::new();
        for torrent in *torrents {
            let components: Vec<Vec<&str>> = torrent
                .files
                .iter()
                .map(|file| file.split('/').collect())
                .collect();
            let entries: Vec<(&[&str], u64)> = components
                .iter()
                .map(|component| (component.as_slice(), 30_000_000))
                .collect();
            mount_torrent(
                &fixture.tracker,
                &format!("/{}.torrent", torrent.slug),
                build_pack_torrent(torrent.title, &entries),
            )
            .await;
            links.push(format!(
                "{}/{}.torrent",
                fixture.tracker.uri(),
                torrent.slug
            ));
        }
        let items: Vec<FeedItem<'_>> = torrents
            .iter()
            .zip(&links)
            .map(|(torrent, link)| FeedItem {
                length: 400_000_000,
                seeders: Some(torrent.seeders),
                ..torznab_item(torrent.title, link, 3040)
            })
            .collect();
        mount_search(&fixture.indexer, *query, &feed(&items), None).await;
    }
    fixture
}

fn enqueued_slugs(client: &FakeDownloadClient, tracker: &MockServer) -> Enqueued {
    let prefix = format!("{}/", tracker.uri());
    let last = client.last_enqueued_url().map(|url| {
        url.strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".torrent"))
            .map_or_else(|| url.clone(), str::to_owned)
    });
    Enqueued {
        count: client.enqueued_count(),
        last,
    }
}
