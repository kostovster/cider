// `ciderd rejudge-plan` as the operator runs it: the built binary against a data folder, MusicBrainz served by wiremock.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use cider_core::{GrabStatus, GrabTargetKind, MbId, MediaType, QualityTier, ReleaseType};
use cider_import::AdoptionLock;
use cider_import::music::rejudge::{self, RejudgeSources};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{DB_FILE_NAME, GrabTarget, NewAlbum, NewGrab, NewTrack, NewTrackFile, Storage};
use cider_test_support::FakeMusicMetadataProvider;
use cider_test_support::media_files::{self, AudioTags};
use lofty::tag::TagType;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

const PEPPER: &str = "e2e-rejudge-plan-pepper";
const KEY_FILE: &str = "instance_key";
const RELEASE_GROUP: &str = "3411f535-e705-32f8-9f63-82aa188f9e4a";
const RELEASE: &str = "967a9b56-51b6-4ff9-95e2-e61b08aba0bc";
const RECORDING: &str = "8694a098-40b0-4706-92c8-0f9eefedea3b";
const TITLE: &str = "Chicken in a Box";
const TRACK_MS: i64 = 505_400;
const FILE_MS: u64 = 299_600;
const PATIENCE: Duration = Duration::from_secs(30);

struct Instance {
    data: TempDir,
    _library: TempDir,
    scratch: TempDir,
    file: PathBuf,
}

impl Instance {
    async fn seed() -> Self {
        let data = TempDir::new().expect("the data folder");
        let library = TempDir::new().expect("the library");
        let db = data.path().join(DB_FILE_NAME);
        test_util::seed_at(&db);
        let storage = Storage::open(&db).await.expect("open the seeded database");
        boot_inputs::seed_boot_inputs(&storage, &db, PEPPER, &boot_inputs::tmdb_and_musicbrainz())
            .await;
        let file = seed_far_file(&storage, library.path()).await;
        storage.close().await;
        Self {
            data,
            _library: library,
            scratch: TempDir::new().expect("the scratch folder"),
            file,
        }
    }

    fn command(&self, musicbrainz: &MockServer) -> Command {
        let config = self.scratch.path().join("ciderd.toml");
        std::fs::write(
            &config,
            format!(
                "[metadata.music]\nbase_url = \"{}/ws/2/\"\n",
                musicbrainz.uri()
            ),
        )
        .expect("write the config");
        let copies = self.copies();
        std::fs::create_dir_all(&copies).expect("mkdir the copies' folder");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ciderd"));
        command
            .arg("--config")
            .arg(&config)
            .arg("--data-dir")
            .arg(self.data.path())
            .arg("rejudge-plan")
            .env("TMPDIR", &copies)
            .env_remove("RUST_LOG");
        command
    }

    async fn plan(&self, musicbrainz: &MockServer) -> Output {
        self.command(musicbrainz)
            .output()
            .await
            .expect("ciderd runs")
    }

    fn start(&self, musicbrainz: &MockServer) -> Child {
        self.command(musicbrainz)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("ciderd starts")
    }

    async fn assert_stopped_clean(&self, stopped: Child, when: &str) {
        let output = tokio::time::timeout(PATIENCE, stopped.wait_with_output())
            .await
            .expect("the stopped command ends")
            .expect("its output reads");
        let told = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.code() == Some(1) && told.contains("stopped by a signal"),
            "a command stopped {when} fails saying so: {} {told}",
            output.status,
        );
        assert_eq!(
            Vec::<OsString>::new(),
            names_in(&self.copies()),
            "a command stopped {when} leaves no copy of the database",
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("rejudge-plan\t"),
            "a command stopped {when} prints no plan",
        );
    }

    fn copies(&self) -> PathBuf {
        self.scratch.path().join("tmp")
    }
}

#[tokio::test]
async fn the_command_prints_what_the_boot_pass_then_does_and_changes_nothing() {
    let instance = Instance::seed().await;
    let musicbrainz = musicbrainz().await;
    let before = (
        files_in(instance.data.path()),
        std::fs::read(&instance.file).expect("the library file"),
    );

    let output = instance.plan(&musicbrainz).await;
    let printed = String::from_utf8(output.stdout).expect("UTF-8 output");
    let planned: Vec<Value> = printed
        .lines()
        .filter_map(|line| line.strip_prefix("rejudge-plan\t"))
        .map(|line| serde_json::from_str(line).expect("a JSON object a line"))
        .collect();
    let after = (
        files_in(instance.data.path()),
        std::fs::read(&instance.file).expect("the library file still"),
    );
    let set_aside = boot_pass_sets_aside(&instance).await;

    assert!(
        output.status.success(),
        "the command succeeds: {printed} {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        vec![json!({
            "action": "set_aside",
            "file_id": 1,
            "album_id": 1,
            "track_id": 1,
            "path": instance.file.display().to_string(),
            "file_ms": FILE_MS,
            "track_ms": TRACK_MS,
            "target_track_id": null,
            "other_file_id": null,
            "reason": "its title is not its track's",
        })],
        planned,
        "the one wrong file is planned to be set aside on its title",
    );
    assert!(
        before == after,
        "the data folder and the library file are as they were: {:?}",
        after.0.keys(),
    );
    assert_eq!(
        (Vec::<OsString>::new(), 1),
        (names_in(&instance.copies()), set_aside,),
        "the command's copy of the database is gone, and the boot pass does what it printed",
    );
}

#[tokio::test]
async fn a_data_folder_without_its_key_is_refused_and_gets_none() {
    let instance = Instance::seed().await;
    let key = instance.data.path().join(KEY_FILE);
    std::fs::remove_file(&key).expect("the key goes");
    let before = files_in(instance.data.path());
    let musicbrainz = MockServer::start().await;

    let output = instance.plan(&musicbrainz).await;
    let told = String::from_utf8_lossy(&output.stderr).into_owned();

    assert!(
        !output.status.success() && told.contains(&key.display().to_string()),
        "the command fails naming the key it misses: {told}",
    );
    assert!(
        before == files_in(instance.data.path()) && names_in(&instance.copies()).is_empty(),
        "no key is created and no copy is left",
    );
}

#[tokio::test]
async fn a_command_stopped_while_it_plans_removes_its_copy_and_fails() {
    for signal in ["-TERM", "-INT"] {
        let instance = Instance::seed().await;
        let asked = Arc::new(Notify::new());
        let musicbrainz = silent_musicbrainz(&asked).await;
        let running = instance.start(&musicbrainz);
        tokio::time::timeout(PATIENCE, asked.notified())
            .await
            .expect("the plan asks MusicBrainz");

        stop(&running, signal).await;

        instance
            .assert_stopped_clean(running, "while it asks MusicBrainz")
            .await;
    }
}

// The key file is a pipe, so the command waits for its key inside the copy
// step, its folder already made, until the test writes it.
#[tokio::test]
async fn a_command_stopped_while_it_copies_removes_its_folder_and_fails() {
    let instance = Instance::seed().await;
    let musicbrainz = silent_musicbrainz(&Arc::new(Notify::new())).await;
    let key = instance.data.path().join(KEY_FILE);
    let held = instance.scratch.path().join("held_key");
    std::fs::rename(&key, &held).expect("hold the key back");
    run(Command::new("mkfifo").arg(&key)).await;
    let running = instance.start(&musicbrainz);
    daemon::eventually(PATIENCE, Duration::from_millis(20), async || {
        (!names_in(&instance.copies()).is_empty())
            .then_some(())
            .ok_or_else(|| "the command makes its folder".to_owned())
    })
    .await;

    stop(&running, "-TERM").await;
    // Bounded, as a command that is already gone never reads the key.
    run(Command::new("timeout")
        .args(["10", "sh", "-c", "cat \"$0\" > \"$1\""])
        .arg(&held)
        .arg(&key))
    .await;

    instance
        .assert_stopped_clean(running, "while it copies")
        .await;
}

async fn stop(running: &Child, signal: &str) {
    let pid = running.id().expect("the command still runs");
    run(Command::new("kill").arg(signal).arg(pid.to_string())).await;
}

async fn run(command: &mut Command) {
    command.status().await.expect("the helper runs");
}

// Tells `asked` of each request and answers none within a test.
async fn silent_musicbrainz(asked: &Arc<Notify>) -> MockServer {
    let server = MockServer::start().await;
    let asked = Arc::clone(asked);
    Mock::given(method("GET"))
        .respond_with(move |_request: &Request| {
            asked.notify_one();
            ResponseTemplate::new(200).set_delay(Duration::from_mins(2))
        })
        .mount(&server)
        .await;
    server
}

async fn boot_pass_sets_aside(instance: &Instance) -> usize {
    let storage = Storage::open(&instance.data.path().join(DB_FILE_NAME))
        .await
        .expect("open the database");
    let listings = FakeMusicMetadataProvider::new()
        .with_release_group_listings(&mbid(RELEASE_GROUP), Vec::new())
        .with_recording_listed_lengths(&mbid(RECORDING), vec![TRACK_MS]);
    let stopping = AtomicBool::new(false);
    let done = rejudge::run(
        &RejudgeSources {
            storage: &storage,
            listings: &listings,
            fingerprints: None,
            stopping: &stopping,
        },
        &AdoptionLock::default(),
        &[],
        at(9_000),
    )
    .await;
    storage.close().await;
    done.set_aside
}

// Lists the track at its stored length alone, on its release and its recording.
async fn musicbrainz() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ws/2/release"))
        .and(query_param("release-group", RELEASE_GROUP))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "release-count": 1,
            "releases": [{ "id": RELEASE, "media": [{ "position": 1, "tracks": [{
                "position": 1, "number": "1", "title": TITLE, "length": TRACK_MS,
                "recording": { "id": RECORDING, "length": TRACK_MS },
            }] }] }],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/ws/2/recording/{RECORDING}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": RECORDING, "title": TITLE, "length": TRACK_MS, "releases": [],
        })))
        .expect(1)
        .mount(&server)
        .await;
    server
}

async fn seed_far_file(storage: &Storage, root: &Path) -> PathBuf {
    let placement = Placement::seed(
        storage,
        &root.display().to_string(),
        test_util::quality_profile(
            "Lossless",
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        ),
    )
    .await;
    let metadata = storage.metadata_profiles().list().await.expect("profiles")[0].id;
    let artist = storage
        .artists()
        .create(&test_util::new_artist("Mr. Scruff", placement, metadata))
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(mbid(RELEASE_GROUP)),
            title: "Mr. Scruff".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: Some(mbid(RECORDING)),
            disc_number: 1,
            track_number: 1,
            title: TITLE.to_owned(),
            duration_ms: Some(TRACK_MS),
        })
        .await
        .expect("track");
    let path = root
        .join("Mr. Scruff")
        .join("Mr. Scruff")
        .join("01 - Chicken in a Box.flac");
    let header = media_files::flac(Duration::from_millis(FILE_MS), 16, 44_100).expect("a stream");
    media_files::write_tagged(
        &path,
        &[header, vec![9; 4_096]].concat(),
        TagType::VorbisComments,
        &AudioTags {
            track: Some(1),
            title: Some("Bonce"),
            ..AudioTags::default()
        },
    );
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album.id,
            }),
            status: GrabStatus::Imported,
            ..test_util::new_grab("scruff", "Mr. Scruff", 50)
        })
        .await
        .expect("grab");
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: track.id,
            path: path.display().to_string(),
            size_bytes: 1,
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(100),
            grab_id: Some(grab.id),
        })
        .await
        .expect("record the file");
    path
}

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("a valid id")
}

fn names_in(folder: &Path) -> Vec<OsString> {
    std::fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| entry.expect("an entry").file_name())
        .collect()
}

fn files_in(folder: &Path) -> BTreeMap<OsString, Vec<u8>> {
    std::fs::read_dir(folder)
        .expect("the folder")
        .map(|entry| {
            let entry = entry.expect("an entry");
            let bytes = std::fs::read(entry.path()).expect("the file");
            (entry.file_name(), bytes)
        })
        .collect()
}
