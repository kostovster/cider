// A music folder on a real disk, the library that records it, and a ciderd that scans it as the operator does.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use jiff::civil::date;
use jiff::tz::TimeZone;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::MockServer;

use cider_core::{MbId, MediaType, QualityTier, ReleaseType};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{
    LibrarySettingsUpdate, MetadataSettingsUpdate, NewAlbum, NewArtist, NewScanReviewItem,
    NewTrack, NewTrackFile, PlexSettingsUpdate, ReviewMedia, ReviewStatus, ScanRun, Storage,
};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{ApiClient, e2e, scan_fixture};

use crate::{boot_inputs, daemon};

const HMAC_KEY: &str = "e2e-music-scan-hmac-key";
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
pub const PATIENCE: Duration = Duration::from_mins(1);
pub const POLL: Duration = Duration::from_millis(20);
// The music section of the Plex server a library refreshes.
pub const MUSIC_REFRESH: &str = "/library/sections/7/refresh";

pub struct Library {
    data: TempDir,
    pub music: PathBuf,
    api_key: String,
    musicbrainz: MockServer,
    config: PathBuf,
}

impl Library {
    pub async fn new(switches: LibrarySettingsUpdate) -> Self {
        let data = TempDir::new().expect("a data folder");
        let music = data.path().join("music");
        std::fs::create_dir(&music).expect("a music folder");
        let musicbrainz = scan_fixture::musicbrainz_scan_mock().await;
        let config = data.path().join("ciderd.toml");
        let db = data.path().join("cider.db");
        e2e::write_config(
            &config,
            &db,
            &format!(
                "[metadata.music]\nbase_url = \"{}/ws/2/\"\n",
                musicbrainz.uri()
            ),
        )
        .expect("write the config");
        test_util::seed_at(&db);
        let storage = Storage::open(&db).await.expect("open the database");
        let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
        let metadata = MetadataSettingsUpdate {
            tmdb_api_key: None,
            ..boot_inputs::tmdb_and_musicbrainz()
        };
        boot_inputs::seed_boot_inputs(&storage, &db, HMAC_KEY, &metadata).await;
        storage
            .library_settings()
            .put(&switches, 1)
            .await
            .expect("the switches are stored");
        storage.close().await;
        Self {
            data,
            music,
            api_key,
            musicbrainz,
            config,
        }
    }

    // The next cider asks `plex` for its refreshes.
    pub async fn refreshes(&self, plex: &MockServer) {
        let storage = self.open().await;
        boot_inputs::allow_private_egress(&storage, 1, |_row| {}).await;
        storage
            .plex_settings()
            .put(
                &PlexSettingsUpdate {
                    url: Some(plex.uri()),
                    token: Some("plex-token".to_owned()),
                    movies_section: None,
                    series_section: None,
                    music_section: Some("7".to_owned()),
                    genres_and_covers: false,
                },
                1,
            )
            .await
            .expect("the Plex server is stored");
        storage.close().await;
    }

    pub async fn open(&self) -> Storage {
        Storage::open(&self.data.path().join("cider.db"))
            .await
            .expect("open the database")
    }

    pub async fn shelf(&self) -> Shelf {
        let storage = self.open().await;
        let root = self.music.display().to_string();
        let placement = Placement::on_seeded_profile(&storage, MediaType::Music, &root).await;
        let metadata_profile = storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default metadata profile")
            .id;
        Shelf {
            storage,
            root: self.music.clone(),
            placement,
            metadata_profile,
        }
    }

    // What the last scan's row says while no cider runs.
    pub async fn run(&self) -> ScanRun {
        let storage = self.open().await;
        let run = storage.scan_run().get().await.expect("the run");
        storage.close().await;
        run
    }

    // The words of every album search so far, in the order they were asked.
    pub async fn searched(&self) -> Vec<String> {
        self.musicbrainz
            .received_requests()
            .await
            .expect("the mock records requests")
            .iter()
            .filter(|request| request.url.path() == "/ws/2/release-group")
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _)| name == "query")
                    .map(|(_, words)| words.into_owned())
            })
            .collect()
    }

    pub async fn start(&self) -> Cider {
        self.start_as(Command::new(env!("CARGO_BIN_EXE_ciderd")))
            .await
    }

    // A cider that file permissions bind even when the tests run as root, as they bind a real one.
    pub async fn start_bound_by_permissions(&self) -> Cider {
        let root = std::fs::metadata("/proc/self").expect("a process").uid() == 0;
        let command = if root {
            let mut command = Command::new("setpriv");
            command
                .arg("--bounding-set=-dac_override,-dac_read_search")
                .arg(env!("CARGO_BIN_EXE_ciderd"));
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_ciderd"))
        };
        self.start_as(command).await
    }

    async fn start_as(&self, mut ciderd: Command) -> Cider {
        let mut child = ciderd
            .args(["--host", "127.0.0.1", "--port", "0", "--config"])
            .arg(&self.config)
            .env(
                "RUST_LOG",
                "warn,ciderd=info,cider_import::music::tidy=info,cider_import::music::tagging=info",
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ciderd starts");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let readers = vec![
            daemon::spawn_line_reader(child.stdout.take().expect("stdout"), Arc::clone(&lines)),
            daemon::spawn_line_reader(child.stderr.take().expect("stderr"), Arc::clone(&lines)),
        ];
        let addr = daemon::eventually(PATIENCE, POLL, async || {
            let port = e2e::listening_port(child.id()).ok_or("ciderd does not listen")?;
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            match reqwest::get(format!("http://{addr}/ready")).await {
                Ok(answer) if answer.status().is_success() => Ok(addr),
                answer => Err(format!("ciderd is not ready: {answer:?} {lines:#?}")),
            }
        })
        .await;
        Cider {
            child,
            lines,
            readers,
            addr,
            api_key: self.api_key.clone(),
        }
    }
}

// A running ciderd whose output is kept.
pub struct Cider {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    readers: Vec<JoinHandle<()>>,
    addr: SocketAddr,
    api_key: String,
}

impl Cider {
    fn client(&self) -> ApiClient {
        ApiClient::new(self.addr, self.api_key.clone())
    }

    async fn status(&self) -> Value {
        self.client()
            .get_json("/api/library/scan", StatusCode::OK)
            .await
    }

    pub async fn start_scan(&self) {
        self.client()
            .post_json("/api/library/scan", &json!({}), StatusCode::OK)
            .await;
    }

    // Until `count`, a number the scan's status carries, has reached `least`.
    pub async fn await_count(&self, count: &str, least: i64) {
        daemon::eventually(PATIENCE, Duration::from_millis(2), async || {
            let status = self.status().await;
            if least <= status[count].as_i64().expect("a count") {
                Ok(())
            } else {
                Err(format!("{count} does not come to {least}: {status}"))
            }
        })
        .await;
    }

    // Answers the ended run's status.
    pub async fn await_scan(&self) -> Value {
        daemon::eventually(PATIENCE, POLL, async || {
            let status = self.status().await;
            let state = status["state"].as_str().expect("a state");
            assert_ne!("failed", state, "the scan failed: {status}");
            if state == "completed" {
                Ok(status)
            } else {
                Err(format!("the scan did not end: {status}"))
            }
        })
        .await
    }

    pub async fn scan(&self) -> Value {
        self.start_scan().await;
        self.await_scan().await
    }

    pub async fn refresh(&self, album_id: i64) -> Value {
        self.client()
            .post_json(
                &format!("/api/albums/{album_id}/refresh"),
                &json!({}),
                StatusCode::OK,
            )
            .await
    }

    // The folders waiting on the review, below `root`.
    pub async fn pending(&self, root: &Path) -> BTreeSet<String> {
        self.client()
            .get_json(
                "/api/library/scan/review?limit=200&offset=0",
                StatusCode::OK,
            )
            .await["items"]
            .as_array()
            .expect("the pending rows")
            .iter()
            .map(|row| below(root, Path::new(row["path"].as_str().expect("a path"))))
            .collect()
    }

    // Ends it as a service manager does and answers what it logged.
    pub async fn stop(self) -> Vec<String> {
        let (ended, lines) = self.end("-TERM").await;
        assert!(ended.success(), "ciderd stops cleanly: {ended} {lines:#?}");
        lines
    }

    // Ends it at once, as a power cut does.
    pub async fn kill(self) {
        self.end("-KILL").await;
    }

    async fn end(mut self, signal: &str) -> (ExitStatus, Vec<String>) {
        let told = Command::new("kill")
            .arg(signal)
            .arg(self.child.id().to_string())
            .status()
            .expect("kill runs");
        assert!(told.success(), "ciderd takes the signal");
        let ended = daemon::eventually(PATIENCE, POLL, async || {
            self.child
                .try_wait()
                .expect("ciderd is waited for")
                .ok_or_else(|| format!("ciderd did not stop: {:#?}", self.lines))
        })
        .await;
        for reader in self.readers.drain(..) {
            reader.join().expect("its output is read to the end");
        }
        let lines = std::mem::take(&mut *self.lines.lock().expect("lines lock"));
        (ended, lines)
    }
}

impl Drop for Cider {
    // A failed test leaves no process behind.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// The library before its cider starts; every path is below the music folder.
pub struct Shelf {
    pub storage: Storage,
    pub root: PathBuf,
    placement: Placement,
    metadata_profile: i64,
}

impl Shelf {
    pub async fn artist(&self, name: &str) -> i64 {
        self.add_artist(test_util::new_artist(
            name,
            self.placement,
            self.metadata_profile,
        ))
        .await
    }

    pub async fn various_artists(&self) -> i64 {
        self.add_artist(NewArtist {
            mb_id: Some(MbId::try_from(VARIOUS_ARTISTS).expect("an id")),
            ..test_util::new_artist("Various Artists", self.placement, self.metadata_profile)
        })
        .await
    }

    async fn add_artist(&self, artist: NewArtist) -> i64 {
        self.storage
            .artists()
            .create(&artist)
            .await
            .expect("an artist")
            .id
    }

    pub async fn album(&self, artist_id: i64, title: &str, year: i16) -> i64 {
        let released_at = date(year, 1, 1)
            .to_zoned(TimeZone::UTC)
            .expect("a day")
            .timestamp();
        self.storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(released_at),
                monitored: false,
            })
            .await
            .expect("an album")
            .id
    }

    // The album's first song, on disk and on record; answers its track.
    pub async fn song(&self, album_id: i64, title: &str, path: &str) -> i64 {
        self.file(path);
        self.record(album_id, 1, title, path).await
    }

    // Track `number` of the album with the file at `path`, whatever lies there; answers the track.
    pub async fn record(&self, album_id: i64, number: u16, title: &str, path: &str) -> i64 {
        let track = self
            .storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: None,
            })
            .await
            .expect("a track")
            .id;
        self.storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track,
                path: self.root.join(path).display().to_string(),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(2),
                grab_id: None,
            })
            .await
            .expect("a recorded file");
        track
    }

    pub async fn credit(&self, album_id: i64, track: i64, artists: &str) {
        self.storage
            .tracks()
            .fill_artist_credits(album_id, &HashMap::from([(track, artists.to_owned())]))
            .await
            .expect("a stored credit");
    }

    pub fn file(&self, path: &str) {
        let file = self.root.join(path);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("mkdir");
        std::fs::write(&file, path).expect("a file");
    }

    // A tagged song no row records, in `<artist>/<folder>`.
    pub fn stranger(&self, artist: &str, album: &str, folder: &str, number: u32, title: &str) {
        let folder = self.root.join(artist).join(folder);
        std::fs::create_dir_all(&folder).expect("mkdir");
        media_files::write_tagged_flac(
            &folder.join(format!("{number:02} - {title}.flac")),
            Some(Duration::from_secs(200)),
            &AudioTags {
                artist: Some(artist),
                album: Some(album),
                title: Some(title),
                track: Some(number),
                ..AudioTags::default()
            },
        );
    }

    pub async fn skipped(&self, folder: &str) {
        let rows = self.storage.scan_review_items();
        let row = rows
            .upsert(&NewScanReviewItem {
                media_type: ReviewMedia::Music,
                path: self.root.join(folder).display().to_string(),
                parsed_guess: None,
                candidates: "[]".to_owned(),
                created_at: 1,
            })
            .await
            .expect("a review row");
        assert!(
            rows.resolve(row.id, ReviewStatus::Skipped, 2)
                .await
                .expect("the row resolves"),
            "the folder is skipped",
        );
    }
}

// Every file below `root`, and every folder that holds nothing.
pub fn tree(root: &Path) -> BTreeSet<String> {
    let mut left = vec![root.to_path_buf()];
    let mut found = BTreeSet::new();
    while let Some(folder) = left.pop() {
        let mut entries = std::fs::read_dir(&folder)
            .expect("a folder reads")
            .peekable();
        if entries.peek().is_none() {
            found.insert(below(root, &folder));
        }
        for entry in entries {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                left.push(path);
            } else {
                found.insert(below(root, &path));
            }
        }
    }
    found
}

pub fn below(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("a path below the music folder")
        .display()
        .to_string()
}
