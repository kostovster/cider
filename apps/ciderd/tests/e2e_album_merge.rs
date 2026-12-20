// End-to-end proof that the track-population walk makes one album of two that are one work.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod boot_inputs;
// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod daemon;

use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{MbId, MediaType, QualityTier, ReleaseType};
use cider_storage::test_util::at;
use cider_storage::{NewAlbum, NewArtist, NewRootFolder, NewTrack, NewTrackFile, Storage};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{ApiClient, Harness};
use serde_json::Value;
use wiremock::MockServer;

const HMAC_KEY: &str = "e2e-album-merge-hmac-key";
const ARTIST_MB: &str = "4f0a5ad8-7b1c-4c9e-9d1a-6b0f3c2e1a01";
const KEPT_RG: &str = "7af1d45b-0000-4000-8000-000000000001";
const REMOVED_RG: &str = "56822b79-0000-4000-8000-000000000002";
const RECORDINGS: [&str; 3] = [
    "0a1b2c3d-0000-4000-8000-000000000011",
    "0a1b2c3d-0000-4000-8000-000000000012",
    "0a1b2c3d-0000-4000-8000-000000000013",
];
const TITLES: [&str; 3] = ["Find Your Rhythm", "Sundown", "Night Drive"];
const LENGTH_MS: u64 = 200_000;

fn mbid(id: &str) -> MbId {
    MbId::try_from(id).expect("valid mbid")
}

struct Seeded {
    api_key: String,
    kept_folder: PathBuf,
    removed_folder: PathBuf,
}

#[tokio::test]
async fn the_track_walk_merges_two_albums_that_are_one_work() {
    // A provider that answers nothing: the walk's merge needs no request.
    let provider = MockServer::start().await;
    let builder = Harness::builder(env!("CARGO_BIN_EXE_ciderd")).expect("harness builder");
    let music_root = builder.dir().join("music");
    let seeded = seed(builder.db_path(), &music_root).await;

    let harness = builder
        .config(&format!(
            "[metadata.tmdb]\nbase_url = \"{uri}/3/\"\nimage_base_url = \"{uri}/img/\"\n\n\
             [metadata.music]\nbase_url = \"{uri}/ws/2/\"\n",
            uri = provider.uri()
        ))
        .spawn()
        .await
        .expect("ciderd boots and serves health");
    let client = ApiClient::new(harness.addr(), seeded.api_key.clone());

    let artist = await_one_album(&client).await;
    let kept_files: Vec<String> = std::fs::read_dir(&seeded.kept_folder)
        .expect("the kept album's folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    assert_eq!(
        (Some(1), 3, false),
        (
            artist["album_count"].as_u64(),
            kept_files.len(),
            seeded.removed_folder.exists(),
        ),
        "the walk at boot keeps one album, its copy deleted and its other file moved into \
         the kept album's folder, whose old folder goes: {artist} {kept_files:?}",
    );
}

async fn await_one_album(client: &ApiClient) -> Value {
    daemon::eventually(
        Duration::from_secs(45),
        Duration::from_millis(200),
        async || {
            let artists = client
                .get_json("/api/artists", reqwest::StatusCode::OK)
                .await;
            let artist = artists
                .as_array()
                .expect("artists array")
                .iter()
                .find(|artist| artist["mb_id"].as_str() == Some(ARTIST_MB))
                .cloned()
                .expect("the seeded artist is listed");
            if artist["album_count"].as_u64() == Some(1) {
                Ok(artist)
            } else {
                Err(format!(
                    "the two albums did not become one within 45s: {artist}"
                ))
            }
        },
    )
    .await
}

async fn seed(db_path: &Path, music_root: &Path) -> Seeded {
    cider_storage::test_util::seed_at(db_path);
    let storage = Storage::open(db_path).await.expect("open seed db");
    let api_key = boot_inputs::seed_api_key(&storage, HMAC_KEY).await;
    boot_inputs::seed_boot_inputs(
        &storage,
        db_path,
        HMAC_KEY,
        &boot_inputs::tmdb_and_musicbrainz(),
    )
    .await;
    std::fs::create_dir_all(music_root).expect("mkdir the music root");
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: music_root.to_string_lossy().into_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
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
            name: "6th Borough Project".to_owned(),
            sort_name: "6th Borough Project".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: quality,
            root_folder_id: root.id,
            path: None,
            added_at: at(2),
        })
        .await
        .expect("the artist")
        .id;
    let artist_folder = music_root.join("6th Borough Project");
    let kept_folder = artist_folder.join("Find Your Rhythm");
    let removed_folder = artist_folder.join("Find Your Rhythm (Remixes)");
    let kept = album(&storage, artist, KEPT_RG, "Find Your Rhythm").await;
    let removed = album(&storage, artist, REMOVED_RG, "Find Your Rhythm (Remixes)").await;
    // Two files each: the lower id stays, its first track's copy goes and the
    // other album's third track moves onto it.
    holds(&storage, &kept, &kept_folder, 0).await;
    holds(&storage, &kept, &kept_folder, 1).await;
    holds(&storage, &removed, &removed_folder, 0).await;
    holds(&storage, &removed, &removed_folder, 2).await;
    storage.close().await;
    Seeded {
        api_key,
        kept_folder,
        removed_folder,
    }
}

// One track per entry of RECORDINGS, in order.
async fn album(storage: &Storage, artist_id: i64, rg: &str, title: &str) -> Vec<i64> {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(mbid(rg)),
            title: title.to_owned(),
            release_type: ReleaseType::Single,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("the album")
        .id;
    let mut tracks = Vec::new();
    for ((number, recording), name) in (1..).zip(RECORDINGS).zip(TITLES) {
        tracks.push(
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album,
                    mb_id: Some(mbid(recording)),
                    disc_number: 1,
                    track_number: number,
                    title: name.to_owned(),
                    duration_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
                })
                .await
                .expect("the track")
                .id,
        );
    }
    tracks
}

async fn holds(storage: &Storage, tracks: &[i64], folder: &Path, index: usize) {
    let number = u32::try_from(index + 1).expect("fits");
    let path = folder.join(format!("0{number} {}.flac", TITLES[index]));
    media_files::write_tagged_flac(
        &path,
        Some(Duration::from_millis(LENGTH_MS)),
        &AudioTags {
            track: Some(number),
            title: Some(TITLES[index]),
            album_artist: Some("6th Borough Project"),
            recording: Some(RECORDINGS[index]),
            ..AudioTags::default()
        },
    );
    storage
        .track_files()
        .insert(&NewTrackFile {
            track_id: tracks[index],
            path: path.display().to_string(),
            size_bytes: std::fs::metadata(&path).map_or(0, |meta| meta.len()),
            quality: Some(QualityTier::Flac),
            parsed: None,
            imported_at: at(100),
            grab_id: None,
        })
        .await
        .expect("the file is recorded");
}
