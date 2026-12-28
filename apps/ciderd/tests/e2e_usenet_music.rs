// The SABnzbd downloads folder lies outside the harness's directory, which is
// cider's data directory, where no removal deletes a download's files.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lofty::file::TaggedFileExt as _;
use lofty::tag::ItemKey;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_common::cadence;
use cider_core::{
    ApiKeyCredential, GrabStatus, GrabTargetKind, IndexerAuth, MbId, MediaType, QualityTier,
    ReleaseType, TrackerKind,
};
use cider_storage::test_util::at;
use cider_storage::{
    GrabTarget, LibrarySettingsUpdate, NewAlbum, NewArtist, NewIndexer, NewRootFolder, NewTrack,
    NewTrackFile, PlexSettingsUpdate, Storage,
};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::mocks::{
    ALBUM_NZB, COMPILATION_NZB, SABNZBD_COMPLETE_DIR, SabnzbdDelete, sabnzbd_capture,
    sabnzbd_client_row, sabnzbd_deletes, sabnzbd_mock_completing, usenet_newznab_mock,
};
use cider_test_support::{ApiClient, Harness, HarnessBuilder};

const HMAC_KEY: &str = "e2e-usenet-music-hmac-key";
const SEED_UNIX: i64 = 978_307_200; // 2001-01-01T00:00:00Z
const USENET_INDEXER: &str = "usenet";
// The newznab category of a lossless music release.
const MUSIC_CATEGORY: u16 = 3040;
const NZB_PATH: &str = "/getnzb/1.nzb";

const ARTIST: &str = "Cider Test Band";
const ARTIST_MB: &str = "8e1c0f4a-0000-4000-8000-000000000001";
const ALBUM: &str = "Cider Album";
const ALBUM_RG: &str = "8e1c0f4a-0000-4000-8000-000000000002";
const TITLES: [&str; 2] = ["First Song", "Second Song"];
const RECORDINGS: [&str; 2] = [
    "8e1c0f4a-0000-4000-8000-000000000011",
    "8e1c0f4a-0000-4000-8000-000000000012",
];
const LENGTH_MS: u64 = 200_000;

const ALBUM_RELEASE: &str = "Cider Test Band - Cider Album (2001) [FLAC]";
const ALBUM_JOB: &str = "4f6d2a1e-3b5c-4d7e-9f80-1a2b3c4d5e6f";
const COMPILATION_RELEASE: &str = "Various Artists - Late Night Tales (2001) [FLAC]";
const TRACK_JOB: &str = "5a7e3b2f-4c6d-4e8f-8a91-2b3c4d5e6f70";
// The file the one-file job holds, under the name SABnzbd's deobfuscation may
// give it rather than the one its NZB quotes.
const TRACK_JOB_FILE: &str = "Late Night Tales.flac";
const KEPT_TRACK_FILE: &str = "05 - Cider Test Band - Second Song.flac";
// The album artist a download's songs name, who is not the library's.
const SOMEBODY: &str = "Somebody Else";
const MUSIC_REFRESH: &str = "/library/sections/7/refresh";

#[tokio::test]
async fn a_usenet_album_grab_imports_and_leaves_sabnzbd_with_its_output() {
    let provider = MockServer::start().await;
    let indexer = usenet_newznab_mock(ALBUM_RELEASE, &MUSIC_CATEGORY.to_string(), ALBUM_NZB).await;
    let sab = sabnzbd_mock_completing(completed_job(ALBUM_JOB, ALBUM_RELEASE, ALBUM_RELEASE)).await;
    let downloads = TempDir::new().expect("the SABnzbd downloads folder");
    let job = downloads.path().join("cider").join(ALBUM_RELEASE);
    for (index, title) in TITLES.iter().enumerate() {
        flac(
            &job.join(format!("0{} - {title}.flac", index + 1)),
            &Tags::of_the_album(index),
        );
    }
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let music_root = builder.dir().join("music");
    let db_path = builder.db_path().to_path_buf();
    let seeded = seed(&db_path, &music_root, &indexer, &sab, downloads.path()).await;
    let mut harness = boot(builder, &provider).await;
    let client = ApiClient::new(harness.addr(), seeded.api_key.clone());

    await_every_track_filed(&client, seeded.album_id).await;
    let deletes = await_job_removed(&sab, ALBUM_JOB).await;
    let fetches = requests_to(&indexer, NZB_PATH).await;
    let uploads = uploaded_nzbs(&sab).await;
    harness.shutdown().await.expect("shutdown");
    let grab = recorded_grab(&db_path, ALBUM_JOB).await;

    assert_eq!(
        (
            1,
            vec![String::from_utf8_lossy(ALBUM_NZB).trim_end().to_owned()],
            true,
            false,
            (
                seeded.sab_id,
                GrabStatus::Imported,
                Some(album_target(seeded.album_id))
            ),
        ),
        (
            fetches,
            uploads
                .iter()
                .map(|upload| nzb_of(upload))
                .collect::<Vec<_>>(),
            deletes.contains(&history_delete(ALBUM_JOB)),
            job.exists(),
            grab,
        ),
        "the loop fetches the album's NZB once, checks its file list and sends it whole; \
         its tracks land, and the job and its folder leave SABnzbd",
    );
}

#[tokio::test]
async fn an_album_carries_cider_s_names_when_plex_hears_of_it_and_with_the_switch_off_the_download_s()
 {
    for switched_on in [true, false] {
        let provider = MockServer::start().await;
        let indexer =
            usenet_newznab_mock(ALBUM_RELEASE, &MUSIC_CATEGORY.to_string(), ALBUM_NZB).await;
        let sab =
            sabnzbd_mock_completing(completed_job(ALBUM_JOB, ALBUM_RELEASE, ALBUM_RELEASE)).await;
        let downloads = TempDir::new().expect("the SABnzbd downloads folder");
        let job = downloads.path().join("cider").join(ALBUM_RELEASE);
        let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
        let music_root = builder.dir().join("music");
        let mut downloaded = Vec::new();
        let mut landed = Vec::new();
        for (index, title) in TITLES.iter().enumerate() {
            let name = format!("0{} - {title}.flac", index + 1);
            let source = job.join(&name);
            flac(
                &source,
                &Tags {
                    album_artist: SOMEBODY,
                    ..Tags::of_the_album(index)
                },
            );
            downloaded.push(Landed::at(&source));
            landed.push(
                music_root
                    .join(ARTIST)
                    .join("Cider Album (2001)")
                    .join(name),
            );
        }
        let (plex, heard) = plex_reading(landed.clone()).await;
        let db_path = builder.db_path().to_path_buf();
        let seeded = seed(&db_path, &music_root, &indexer, &sab, downloads.path()).await;
        name_songs_and_refresh(&db_path, switched_on, &plex).await;
        let mut harness = boot(builder, &provider).await;
        let client = ApiClient::new(harness.addr(), seeded.api_key.clone());

        await_every_track_filed(&client, seeded.album_id).await;
        await_job_removed(&sab, ALBUM_JOB).await;
        harness.shutdown().await.expect("shutdown");

        let now: Vec<Landed> = landed.iter().map(|song| Landed::at(song)).collect();
        assert_eq!(
            Some(&now),
            heard.lock().expect("lock").first(),
            "the songs are what they stay by the time Plex is asked",
        );
        if switched_on {
            assert_eq!(
                (
                    vec![Some(ARTIST.to_owned()); 2],
                    vec![Some("2001".to_owned()); 2],
                    true,
                ),
                (
                    now.iter().map(|song| song.album_artist.clone()).collect(),
                    now.iter().map(|song| song.year.clone()).collect(),
                    now.iter()
                        .zip(&downloaded)
                        .all(|(song, source)| song.inode != source.inode),
                ),
                "each song is a copy of its own with cider's names",
            );
        } else {
            assert_eq!(downloaded, now, "each song is the download's own file");
        }
    }
}

// A song as it lies on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Landed {
    inode: u64,
    bytes: Vec<u8>,
    album_artist: Option<String>,
    year: Option<String>,
}

impl Landed {
    fn at(path: &Path) -> Self {
        let song = lofty::read_from_path(path).expect("a song");
        let text = |key| {
            song.primary_tag()
                .and_then(|tag| tag.get_string(key))
                .map(str::to_owned)
        };
        Self {
            inode: std::fs::metadata(path).expect("a song").ino(),
            bytes: std::fs::read(path).expect("a song"),
            album_artist: text(ItemKey::AlbumArtist),
            year: text(ItemKey::RecordingDate),
        }
    }
}

// A Plex server that reads `songs` each time it is asked to refresh its music, as the real one does.
async fn plex_reading(songs: Vec<PathBuf>) -> (MockServer, Arc<Mutex<Vec<Vec<Landed>>>>) {
    let server = MockServer::builder().start().await;
    let heard = Arc::new(Mutex::new(Vec::new()));
    let reads = Arc::clone(&heard);
    Mock::given(method("GET"))
        .and(path(MUSIC_REFRESH))
        .respond_with(move |_request: &Request| {
            let read = songs.iter().map(|song| Landed::at(song)).collect();
            reads.lock().expect("lock").push(read);
            ResponseTemplate::new(200)
        })
        .mount(&server)
        .await;
    (server, heard)
}

async fn name_songs_and_refresh(db_path: &Path, switched_on: bool, plex: &MockServer) {
    let storage = Storage::open(db_path).await.expect("open seed db");
    storage
        .library_settings()
        .put(
            &LibrarySettingsUpdate {
                tidy_music_folders: false,
                tag_music_files: switched_on,
            },
            SEED_UNIX,
        )
        .await
        .expect("the switch is stored");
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
            SEED_UNIX,
        )
        .await
        .expect("the Plex server is stored");
    storage.close().await;
}

#[tokio::test]
async fn a_usenet_track_grab_imports_through_a_one_file_job() {
    let provider = MockServer::start().await;
    let indexer = usenet_newznab_mock(
        COMPILATION_RELEASE,
        &MUSIC_CATEGORY.to_string(),
        COMPILATION_NZB,
    )
    .await;
    let sab = sabnzbd_mock_completing(completed_job(
        TRACK_JOB,
        COMPILATION_RELEASE,
        &format!("{COMPILATION_RELEASE}/{TRACK_JOB_FILE}"),
    ))
    .await;
    let downloads = TempDir::new().expect("the SABnzbd downloads folder");
    let job = downloads.path().join("cider").join(COMPILATION_RELEASE);
    flac(&job.join(TRACK_JOB_FILE), &Tags::of_the_compilation());
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let music_root = builder.dir().join("music");
    let db_path = builder.db_path().to_path_buf();
    let seeded = seed(&db_path, &music_root, &indexer, &sab, downloads.path()).await;
    hold_first_track_ready_for_item_fill(&db_path, &music_root, seeded.album_id).await;
    let mut harness = boot(builder, &provider).await;
    let client = ApiClient::new(harness.addr(), seeded.api_key.clone());

    await_every_track_filed(&client, seeded.album_id).await;
    let deletes = await_job_removed(&sab, TRACK_JOB).await;
    let uploads = uploaded_nzbs(&sab).await;
    harness.shutdown().await.expect("shutdown");
    let grab = recorded_grab(&db_path, TRACK_JOB).await;

    let uploaded: Vec<(usize, bool, bool)> = uploads
        .iter()
        .map(|upload| nzb_of(upload))
        .map(|nzb| {
            (
                nzb.matches("<file ").count(),
                nzb.contains(KEPT_TRACK_FILE),
                [".par2", ".sfv", "Night Walk", "Morning"]
                    .iter()
                    .any(|left_out| nzb.contains(left_out)),
            )
        })
        .collect();
    assert_eq!(
        (
            vec![(1, true, false)],
            true,
            false,
            (
                seeded.sab_id,
                GrabStatus::Imported,
                Some(album_target(seeded.album_id))
            ),
        ),
        (
            uploaded,
            deletes.contains(&history_delete(TRACK_JOB)),
            job.exists(),
            grab,
        ),
        "item fill sends the compilation's NZB trimmed to the track's one file, with no \
         repair or checksum file; the one-file job's file lands on the track, and the job \
         and its folder leave SABnzbd",
    );
}

struct Seeded {
    api_key: String,
    album_id: i64,
    sab_id: i64,
}

async fn seed(
    db_path: &Path,
    music_root: &Path,
    indexer: &MockServer,
    sab: &MockServer,
    downloads: &Path,
) -> Seeded {
    cider_storage::test_util::seed_at(db_path);
    let storage = Storage::open(db_path).await.expect("open seed db");
    boot_inputs::seed_boot_inputs(
        &storage,
        db_path,
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
    boot_inputs::allow_private_egress(&storage, SEED_UNIX, |row| {
        row.import_poll_secs = cadence::IMPORT_POLL.floor();
    })
    .await;
    storage
        .indexers()
        .create(&NewIndexer {
            name: USENET_INDEXER.to_owned(),
            kind: TrackerKind::Newznab,
            url: format!("{}/api", indexer.uri()),
            auth: IndexerAuth::ApiKey(ApiKeyCredential::new("test-key".to_owned())),
            categories: cider_storage::test_util::categories(&[MUSIC_CATEGORY]),
            enabled: true,
            priority: 0,
            timeout_secs: None,
            created_at: SEED_UNIX,
        })
        .await
        .expect("create the Usenet indexer");
    let sab_id = storage
        .download_clients()
        .create(&sabnzbd_client_row(sab, downloads))
        .await
        .expect("store the SABnzbd client")
        .id;
    let album_id = seed_album(&storage, music_root).await;
    storage.close().await;
    Seeded {
        api_key,
        album_id,
        sab_id,
    }
}

async fn seed_album(storage: &Storage, music_root: &Path) -> i64 {
    std::fs::create_dir_all(music_root).expect("mkdir the music root");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: music_root.to_string_lossy().into_owned(),
            media_type: MediaType::Music,
            created_at: at(SEED_UNIX),
        })
        .await
        .expect("the music root");
    let quality = storage
        .quality_profiles()
        .list()
        .await
        .expect("quality profiles")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("the seeded music profile")
        .id;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")[0]
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(ARTIST_MB)),
            name: ARTIST.to_owned(),
            sort_name: ARTIST.to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: quality,
            root_folder_id: root.id,
            path: None,
            added_at: at(SEED_UNIX),
        })
        .await
        .expect("the artist")
        .id;
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist,
            mb_id: Some(mbid(ALBUM_RG)),
            title: ALBUM.to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(SEED_UNIX)),
            monitored: true,
        })
        .await
        .expect("the album")
        .id;
    for ((number, recording), title) in (1..).zip(RECORDINGS).zip(TITLES) {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: album,
                mb_id: Some(mbid(recording)),
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
            })
            .await
            .expect("the track");
    }
    album
}

// Item fill takes an album holding a file and missing another once its own
// searches found nothing twice.
async fn hold_first_track_ready_for_item_fill(db_path: &Path, music_root: &Path, album_id: i64) {
    let storage = Storage::open(db_path).await.expect("open seed db");
    let first = storage.tracks().by_album(album_id).await.expect("tracks")[0].id;
    let held = music_root
        .join(ARTIST)
        .join(format!("{ALBUM} (2001)"))
        .join(format!("01 - {}.flac", TITLES[0]));
    flac(&held, &Tags::of_the_album(0));
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: first,
            path: held.display().to_string(),
            size_bytes: std::fs::metadata(&held).map_or(0, |meta| meta.len()),
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(SEED_UNIX),
            grab_id: None,
        })
        .await
        .expect("the held file is recorded");
    for _ in 0..2 {
        storage
            .albums()
            .count_empty_search_cycle(album_id)
            .await
            .expect("an empty search");
    }
    storage.close().await;
}

async fn boot(builder: HarnessBuilder, provider: &MockServer) -> Harness {
    // A provider that answers nothing: the grab and the import need no request.
    builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n\n\
             [metadata.music]\nbase_url = \"{uri}/ws/2/\"\n",
            uri = provider.uri()
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health")
}

// The SABnzbd history once the job `job` completed: `storage` is its output
// below the `cider` category's folder, the file of a one-file job or the job's
// folder.
fn completed_job(job: &str, name: &str, storage: &str) -> Value {
    let mut history = sabnzbd_capture("history-one-file.json");
    let slot = &mut history["history"]["slots"][0];
    slot["nzo_id"] = json!(job);
    slot["name"] = json!(name);
    slot["nzb_name"] = json!(format!("{name}.nzb"));
    slot["storage"] = json!(format!("{SABNZBD_COMPLETE_DIR}/cider/{storage}"));
    history
}

struct Tags {
    track: u32,
    title: &'static str,
    album: &'static str,
    album_artist: &'static str,
    release_group: Option<&'static str>,
    recording: &'static str,
}

impl Tags {
    fn of_the_album(index: usize) -> Self {
        Self {
            track: u32::try_from(index + 1).expect("fits"),
            title: TITLES[index],
            album: ALBUM,
            album_artist: ARTIST,
            release_group: Some(ALBUM_RG),
            recording: RECORDINGS[index],
        }
    }

    const fn of_the_compilation() -> Self {
        Self {
            track: 5,
            title: TITLES[1],
            album: "Late Night Tales",
            album_artist: "Various Artists",
            release_group: None,
            recording: RECORDINGS[1],
        }
    }
}

fn flac(path: &Path, tags: &Tags) {
    media_files::write_tagged_flac(
        path,
        Some(Duration::from_millis(LENGTH_MS)),
        &AudioTags {
            track: Some(tags.track),
            title: Some(tags.title),
            album: Some(tags.album),
            album_artist: Some(tags.album_artist),
            release_group: tags.release_group,
            recording: Some(tags.recording),
            ..AudioTags::default()
        },
    );
}

async fn await_every_track_filed(client: &ApiClient, album_id: i64) {
    daemon::eventually(
        Duration::from_secs(30),
        Duration::from_millis(200),
        async || {
            let album = client
                .get_json(&format!("/api/albums/{album_id}"), StatusCode::OK)
                .await;
            if album["tracks"]
                .as_array()
                .expect("tracks array")
                .iter()
                .all(|track| track["has_file"] == true)
            {
                Ok(())
            } else {
                Err(format!(
                    "the album's tracks were not all filed within 30s: {album}"
                ))
            }
        },
    )
    .await;
}

// The import removes the download once its grab reads imported, a moment
// after the last track is filed; the caller asserts on what was asked.
async fn await_job_removed(sab: &MockServer, job: &str) -> Vec<SabnzbdDelete> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let deletes = sabnzbd_deletes(sab).await;
        if deletes.contains(&history_delete(job)) || deadline <= Instant::now() {
            return deletes;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn history_delete(job: &str) -> SabnzbdDelete {
    SabnzbdDelete {
        list: "history".to_owned(),
        job: job.to_owned(),
        delete_files: true,
    }
}

async fn requests_to(server: &MockServer, path: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| request.url.path() == path)
        .count()
}

async fn uploaded_nzbs(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .filter(|request| {
            request
                .url
                .query_pairs()
                .any(|(key, value)| key == "mode" && value == "addfile")
        })
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

fn nzb_of(upload: &str) -> String {
    let start = upload.find("<?xml").expect("the upload carries an NZB");
    let end = upload.find("</nzb>").expect("the NZB ends") + "</nzb>".len();
    upload[start..end].to_owned()
}

async fn recorded_grab(db_path: &Path, job: &str) -> (i64, GrabStatus, Option<GrabTarget>) {
    let storage = Storage::open(db_path).await.expect("open the db");
    let grab = storage
        .grab_history()
        .by_external_id(job)
        .await
        .expect("read the grab")
        .expect("the grab is recorded");
    storage.close().await;
    (grab.download_client, grab.status, grab.media_target)
}

const fn album_target(album_id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Album,
        id: album_id,
    }
}

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("valid mbid")
}
