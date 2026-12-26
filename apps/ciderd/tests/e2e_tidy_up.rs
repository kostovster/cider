// The tidy-up of the music folders as the operator meets it: the built binary, its switch on, over a music folder on a real disk, with a scan as the one thing that starts it.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
    NewTrack, NewTrackFile, ReviewMedia, ReviewStatus, ScanPhase, ScanRun, Storage,
};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{ApiClient, e2e, scan_fixture};

const HMAC_KEY: &str = "e2e-tidy-up-hmac-key";
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
const PATIENCE: Duration = Duration::from_mins(1);
const POLL: Duration = Duration::from_millis(20);
const STAYS: &str = "an album stays as it is";
const STARTS: &str = "the tidy-up of the music folders starts";
const ENDED: &str = "the tidy-up of the music folders ended";

// Enough that a stop or a request sent once the first album moved meets the step at work.
const MANY: usize = 300;

#[tokio::test]
async fn a_scan_with_the_switch_on_tidies_up_what_it_can_and_a_second_one_finds_nothing_to_do() {
    let library = Library::new().await;
    a_library_of_every_kind(&library).await;

    let cider = library.start().await;
    let first = cider.scan().await;
    let searched = library.searched().await;
    let pending = cider.pending(&library.music).await;
    let left = tree(&library.music);
    let stamps = scan_fixture::fingerprint_tree(&[library.music.as_path()]);
    let second = cider.scan().await;
    let searched_again = library.searched().await.split_off(searched.len());

    assert_eq!(
        (
            json!(3),
            BTreeSet::from(
                [
                    "Artist/Album (2020)/01 - Track.flac",
                    "Caribou/Swim (2010)/01 - Odessa.flac",
                    "Caribou/Swim (2010)/cover.jpg",
                    "Compilations/Warehouse Nights (1989)/01 - Derrick May - Strings.flac",
                    "Justin Martin/Swamp Thang/01 - Swamp Rat.flac",
                    "Justin Martin/Swamp Thang/02 - Hood Rich.flac",
                    "Nemo Ignotus/Nusquam Zzz (1901)/01 - Nihil.flac",
                    "Nobody/Left Alone/01 - Unasked.flac",
                    "Various Artists/Night Train/01 - Lull.flac",
                ]
                .map(str::to_owned)
            ),
            BTreeSet::from(
                [
                    "Justin Martin/Swamp Thang",
                    "Nemo Ignotus/Nusquam Zzz (1901)"
                ]
                .map(str::to_owned)
            ),
        ),
        (first["tidied_albums"].clone(), left, pending.clone()),
        "one scan settles the copies and tidies up what it can; an album with an unknown song \
         and a compilation whose artists are not known stay: {first}",
    );
    assert_eq!(
        (json!(0), stamps, pending),
        (
            second["tidied_albums"].clone(),
            scan_fixture::fingerprint_tree(&[library.music.as_path()]),
            cider.pending(&library.music).await,
        ),
        "the next scan moves nothing and brings no folder back to the review: {second}",
    );
    assert_eq!(
        2,
        searched_again.len(),
        "it searches the two pending folders alone: {searched_again:?}",
    );
    assert!(
        searched_again.iter().all(|query| searched.contains(query)),
        "and each of them was searched before: {searched_again:?} after {searched:?}",
    );
    let log = cider.stop().await;
    let told = |album: &str| {
        log.iter()
            .filter(|line| line.contains(STAYS) && line.contains(album))
            .count()
    };
    assert_eq!(
        (2, 2, 4, 2, 2),
        (
            told("Swamp Thang"),
            told("Night Train"),
            log.iter().filter(|line| line.contains(STAYS)).count(),
            log.iter().filter(|line| line.contains(STARTS)).count(),
            log.iter().filter(|line| line.contains(ENDED)).count(),
        ),
        "each run frames its tidy-up in the log and names each album that stays once: {log:#?}",
    );
}

// Side by side: an old folder with a cover, already decided on in a review, one song in two folders, a compilation
// whose artists are known and one whose are not, an album with a song no row records, a folder nothing matches and
// one the operator skipped.
async fn a_library_of_every_kind(library: &Library) {
    let shelf = library.shelf().await;
    let caribou = shelf.artist("Caribou").await;
    let old_rip = "Caribou/Caribou - Swim [FLAC]";
    let swim = shelf.album(caribou, "Swim", 2010).await;
    shelf
        .song(
            swim,
            "Odessa",
            &format!("{old_rip}/Caribou - Swim - 01 - Odessa.flac"),
        )
        .await;
    shelf.file(&format!("{old_rip}/cover.jpg"));
    shelf.skipped(old_rip).await;
    let various = shelf.various_artists().await;
    let waiting = shelf.album(various, "Night Train", 1995).await;
    shelf
        .song(
            waiting,
            "Lull",
            "Various Artists/Night Train/01 - Lull.flac",
        )
        .await;
    let credited = shelf.album(various, "Warehouse Nights", 1989).await;
    let strings = shelf
        .song(
            credited,
            "Strings",
            "Various Artists/Warehouse Nights/01 - Strings.flac",
        )
        .await;
    shelf.credit(credited, strings, "Derrick May").await;
    let justin = shelf.artist("Justin Martin").await;
    let thang = shelf.album(justin, "Swamp Thang", 2012).await;
    shelf
        .song(
            thang,
            "Swamp Rat",
            "Justin Martin/Swamp Thang/01 - Swamp Rat.flac",
        )
        .await;
    shelf.stranger(
        "Justin Martin",
        "Swamp Thang",
        "Swamp Thang",
        2,
        "Hood Rich",
    );
    shelf.stranger(
        "Nemo Ignotus",
        "Nusquam Zzz",
        "Nusquam Zzz (1901)",
        1,
        "Nihil",
    );
    shelf.stranger("Nobody", "Left Alone", "Left Alone", 1, "Unasked");
    shelf.skipped("Nobody/Left Alone").await;
    let copies = scan_fixture::stage_album_copies(&library.music);
    shelf.storage.close().await;
    assert_eq!(2, copies.len(), "one song lies in two folders");
}

#[tokio::test]
async fn a_scan_stopped_while_it_tidies_up_goes_on_at_the_next_start_and_counts_each_album_once() {
    let library = Library::new().await;
    let shelf = library.shelf().await;
    let justin = shelf.artist("Justin Martin").await;
    let thang = shelf.album(justin, "Swamp Thang", 2012).await;
    let stays = "Justin Martin/Swamp Thang/01 - Swamp Rat.flac";
    shelf.song(thang, "Swamp Rat", stays).await;
    shelf.file("Justin Martin/Swamp Thang/02 - Hood Rich.flac");
    shelf.skipped("Justin Martin/Swamp Thang").await;
    shelf.many_old_albums().await;
    shelf.storage.close().await;

    let cider = library.start().await;
    cider.start_scan().await;
    cider.await_first_tidied().await;
    let mut log = cider.stop().await;
    let stopped = library.run().await;
    let cider = library.start().await;
    let ended = cider.await_scan().await;
    let after = tree(&library.music);
    let again = cider.scan().await;
    log.extend(cider.stop().await);

    assert!(
        matches!(stopped.state, ScanPhase::Running)
            || stopped.tidied_albums == i64::try_from(MANY).expect("a small count"),
        "a run stopped before its end stays open: {stopped:?} {log:#?}",
    );
    let mut names = many_new_names();
    names.insert(stays.to_owned());
    names.insert("Justin Martin/Swamp Thang/02 - Hood Rich.flac".to_owned());
    assert_eq!(
        (json!(MANY), names, json!(0)),
        (
            ended["tidied_albums"].clone(),
            after,
            again["tidied_albums"].clone(),
        ),
        "the next start tidies up the rest, and the run counts each album once",
    );
    assert_eq!(
        2,
        log.iter().filter(|line| line.contains(STAYS)).count(),
        "the album that stays is named once by each of the two runs, not again for the stop",
    );
}

#[tokio::test]
async fn an_album_refreshed_while_the_scan_tidies_up_is_moved_and_counted_by_one_of_the_two() {
    let library = Library::new().await;
    let shelf = library.shelf().await;
    let last = shelf.many_old_albums().await;
    shelf.storage.close().await;

    let cider = library.start().await;
    cider.start_scan().await;
    cider.await_first_tidied().await;
    let refreshed = cider
        .client()
        .post_json(
            &format!("/api/albums/{last}/refresh"),
            &json!({}),
            StatusCode::OK,
        )
        .await;
    let ended = cider.await_scan().await;

    // The album holds one song, so the refresh answers 1 when it came first.
    let by_refresh = refreshed["tidied"].as_u64().expect("a count of songs");
    let by_scan = ended["tidied_albums"].as_u64().expect("a count of albums");
    assert_eq!(
        (Some(by_refresh + by_scan), many_new_names()),
        (u64::try_from(MANY).ok(), tree(&library.music)),
        "every album is tidied up, the refreshed one once: {refreshed} {ended}",
    );
    cider.stop().await;
}

struct Library {
    data: TempDir,
    music: PathBuf,
    api_key: String,
    musicbrainz: MockServer,
    config: PathBuf,
}

impl Library {
    // The switch is on.
    async fn new() -> Self {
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
            .put(
                &LibrarySettingsUpdate {
                    tidy_music_folders: true,
                },
                1,
            )
            .await
            .expect("the switch goes on");
        storage.close().await;
        Self {
            data,
            music,
            api_key,
            musicbrainz,
            config,
        }
    }

    async fn open(&self) -> Storage {
        Storage::open(&self.data.path().join("cider.db"))
            .await
            .expect("open the database")
    }

    async fn shelf(&self) -> Shelf {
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
    async fn run(&self) -> ScanRun {
        let storage = self.open().await;
        let run = storage.scan_run().get().await.expect("the run");
        storage.close().await;
        run
    }

    // The words of every album search so far, in the order they were asked.
    async fn searched(&self) -> Vec<String> {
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

    async fn start(&self) -> Cider {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ciderd"))
            .args(["--host", "127.0.0.1", "--port", "0", "--config"])
            .arg(&self.config)
            .env(
                "RUST_LOG",
                "warn,ciderd=info,cider_import::music::tidy=info",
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
struct Cider {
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

    async fn start_scan(&self) {
        self.client()
            .post_json("/api/library/scan", &json!({}), StatusCode::OK)
            .await;
    }

    async fn await_first_tidied(&self) {
        daemon::eventually(PATIENCE, Duration::from_millis(2), async || {
            let status = self.status().await;
            if 0 < status["tidied_albums"].as_i64().expect("a count") {
                Ok(())
            } else {
                Err(format!("no album is tidied up: {status}"))
            }
        })
        .await;
    }

    // Answers the ended run's status.
    async fn await_scan(&self) -> Value {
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

    async fn scan(&self) -> Value {
        self.start_scan().await;
        self.await_scan().await
    }

    // The folders waiting on the review, below `root`.
    async fn pending(&self, root: &Path) -> BTreeSet<String> {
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
    async fn stop(mut self) -> Vec<String> {
        let told = Command::new("kill")
            .arg("-TERM")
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
        assert!(ended.success(), "ciderd stops cleanly: {ended} {lines:#?}");
        lines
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
struct Shelf {
    storage: Storage,
    root: PathBuf,
    placement: Placement,
    metadata_profile: i64,
}

impl Shelf {
    async fn artist(&self, name: &str) -> i64 {
        self.add_artist(test_util::new_artist(
            name,
            self.placement,
            self.metadata_profile,
        ))
        .await
    }

    async fn various_artists(&self) -> i64 {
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

    async fn album(&self, artist_id: i64, title: &str, year: i16) -> i64 {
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
    async fn song(&self, album_id: i64, title: &str, path: &str) -> i64 {
        self.file(path);
        let track = self
            .storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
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

    async fn credit(&self, album_id: i64, track: i64, artists: &str) {
        self.storage
            .tracks()
            .fill_artist_credits(album_id, &HashMap::from([(track, artists.to_owned())]))
            .await
            .expect("a stored credit");
    }

    fn file(&self, path: &str) {
        let file = self.root.join(path);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("mkdir");
        std::fs::write(&file, path).expect("a file");
    }

    // A tagged song no row records, in `<artist>/<folder>`.
    fn stranger(&self, artist: &str, album: &str, folder: &str, number: u32, title: &str) {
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

    async fn skipped(&self, folder: &str) {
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

    // `MANY` albums of one song in an old folder each; answers the last one the tidy-up comes to.
    async fn many_old_albums(&self) -> i64 {
        let mut last = 0;
        for number in 0..MANY {
            let name = format!("Band {number:03}");
            let artist = self.artist(&name).await;
            last = self.album(artist, "Record", 2000).await;
            self.song(last, "Tune", &format!("{name}/Old Rip/01 - Tune.flac"))
                .await;
        }
        last
    }
}

fn many_new_names() -> BTreeSet<String> {
    (0..MANY)
        .map(|number| format!("Band {number:03}/Record (2000)/01 - Tune.flac"))
        .collect()
}

// Every file below `root`, and every folder that holds nothing.
fn tree(root: &Path) -> BTreeSet<String> {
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

fn below(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("a path below the music folder")
        .display()
        .to_string()
}
