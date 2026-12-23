// The shared fake download client serves a queue item pointing at a tempdir holding the audio file(s), so the pipeline runs against a real `Storage` + `EventBus` without a live download client or indexer.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cider_common::config::SecretString;
use cider_storage::test_util::{TestStorage, at, quality_profile, storage, track_file};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, civil};
use lofty::tag::TagType;
use serde_json::Value;
use tempfile::TempDir;
use tracing::Event;
use tracing::Instrument as _;
use tracing::field::{Field, Visit};
use tracing::span::Id;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cider_core::{
    Album, GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    ReleaseType, SoulseekMatch, TrackHistoryKind, VARIOUS_ARTISTS_MBID,
};
use cider_download::{
    DownloadClient, DownloadClientAuthKind, DownloadClientConfig, DownloadClientKind,
    EnqueueRequest, FileSelection, PathMappings, QueueState, ReleaseUrl, build as build_download,
};
use cider_events::{BusConfig, EventBus, SafeWebhookUrl, Subscriber};
use cider_import::music::{
    AlbumMatchHint, Listings, MusicImportOutcome, MusicImportPipeline, RefusalReason, TrackRefusal,
};
use cider_import::{AdoptionLock, AlbumRescanSummary, ImportError};
use cider_storage::{
    AlbumUpdate, GrabTarget, GrabbedBy, NewAlbum, NewArtist, NewGrab, NewQualityProfile,
    NewRootFolder, NewTrack, QualityProfileUpdate, Storage,
};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeDownloadClient, scan_fixture};

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec as AlbumTrackSpec,
};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";

struct SeededAlbum {
    artist_id: i64,
    album_id: i64,
    track_ids: Vec<i64>,
}

// One track to seed: `(disc, track, title)`.
type TrackSpec = (u16, u16, &'static str);

// `artist_mb` lets a test seed the V/A sentinel artist for a compilation.
async fn seed_album(
    storage: &Storage,
    root_path: &str,
    artist_mb: &str,
    artist_name: &str,
    album_title: &str,
    year: i64,
    tracks: &[TrackSpec],
) -> SeededAlbum {
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: Path::new(root_path),
            profile: Profile::Own(quality_profile(
                "Lossless",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )),
            metadata: MetadataProfile::FirstListed,
            name: artist_name,
            sort_name: artist_name,
            mb_id: Some(artist_mb),
        },
    )
    .await;
    let release_type = if artist_mb == VARIOUS_ARTISTS_MBID {
        ReleaseType::Compilation
    } else {
        ReleaseType::Album
    };
    let specs: Vec<AlbumTrackSpec<'_>> = tracks
        .iter()
        .map(|&(disc, number, title)| AlbumTrackSpec {
            disc,
            number,
            title,
            length_ms: Some(200_000),
            recording: None,
        })
        .collect();
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: album_title,
            mb_id: Some(ALBUM_RG),
            release_type,
            released_at: Some(at(year_to_secs(year))),
            monitored: true,
            tracks: &specs,
        },
    )
    .await;
    SeededAlbum {
        artist_id,
        album_id: seeded.album.id,
        track_ids: seeded.tracks.iter().map(|track| track.id).collect(),
    }
}

// Good enough for the year display the path builder reads off `released_at`.
fn year_to_secs(year: i64) -> i64 {
    civil::date(i16::try_from(year).expect("year"), 1, 1)
        .to_zoned(TimeZone::UTC)
        .expect("valid year")
        .timestamp()
        .as_second()
}

fn write_flac(path: &Path, tags: &AudioTags<'_>) {
    media_files::write_tagged_flac(path, None, tags);
}

fn release_dir(name: &str) -> (TempDir, PathBuf) {
    let dl = TempDir::new().expect("download dir");
    let release = dl.path().join(name);
    std::fs::create_dir_all(&release).expect("mkdir release");
    (dl, release)
}

async fn event_capture() -> (wiremock::MockServer, EventBus, tokio::task::JoinHandle<()>) {
    // Own listener, not `MockServer::start`'s process-global pool: a pooled
    // server is recycled to the next test the moment this one drops it, so a
    // delivery still in flight when a test ends is recorded against whichever
    // capture now holds that port — a foreign album event carrying the shared
    // `mb_id:` subject and a foreign track count.
    let server = wiremock::MockServer::builder().start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = url::Url::parse(&format!("{}/hook", server.uri())).expect("subscriber url");
    let sub = Subscriber::new(
        "music",
        SafeWebhookUrl::from_url_trusted(url),
        None,
        vec!["cider.media.*".to_owned()],
    );
    let (bus, disp) = EventBus::start(BusConfig::default(), vec![sub]).expect("event bus");
    (server, bus, disp)
}

async fn received_events(server: &wiremock::MockServer) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("received requests recorded")
        .iter()
        .map(|req| serde_json::from_slice(&req.body).expect("event body is json"))
        .collect()
}

// Bounded by a real timeout so a hang fails the test rather than wedging the suite.
async fn collect_events(server: &wiremock::MockServer, at_least: usize) -> Vec<serde_json::Value> {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if server
                .received_requests()
                .await
                .expect("received requests recorded")
                .len()
                >= at_least
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected events delivered within timeout");
    received_events(server).await
}

// The bounded timeout elapsing is the success case — it proves no second event arrived without a fixed wall-clock sleep.
async fn settle_events(server: &wiremock::MockServer, expected: usize) -> Vec<serde_json::Value> {
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        loop {
            if server
                .received_requests()
                .await
                .expect("received requests recorded")
                .len()
                > expected
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    received_events(server).await
}

fn count_of_type(events: &[serde_json::Value], type_str: &str) -> usize {
    events
        .iter()
        .filter(|e| e["type"].as_str() == Some(type_str))
        .count()
}

const TYPE_IMPORTED: &str = "cider.media.imported.v1";
const TYPE_PARTIAL: &str = "cider.media.imported_partial.v1";
const TYPE_CONFLICT: &str = "cider.media.import_conflict.v1";

#[tokio::test]
async fn full_single_disc_album_lands_twelve_files_and_one_album_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=12)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer (1997) [FLAC]");
    for n in 1..=12 {
        write_flac(
            &dir.join(format!("{n:02} Track {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Track {n}"))),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-ok", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-ok",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(12, outcomes.len(), "twelve files imported");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "every file imported: {outcomes:?}",
    );

    // 12 track_files rows, one per track, at paths NN.
    for (idx, &track_id) in seeded.track_ids.iter().enumerate() {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "track {} has one file", idx + 1);
        let expected = format!(
            "{root}/Radiohead/OK Computer (1997)/{:02} - Track {}.flac",
            idx + 1,
            idx + 1
        );
        assert_eq!(expected, files[0].path, "Lidarr-standard single-disc path");
        assert!(Path::new(&files[0].path).exists(), "file landed on disk");
    }

    // EXACTLY one imported.v1 for the album, listing all 12 tracks. No partial.
    let events = collect_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "exactly one album imported.v1: {events:#?}",
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "no partial event");
    let album_event = events
        .iter()
        .find(|e| e["type"].as_str() == Some(TYPE_IMPORTED))
        .expect("imported event");
    assert_eq!(
        format!("mb_id:{ALBUM_RG}"),
        album_event["subject"].as_str().expect("subject"),
        "album subject is mb_id:<release_group>",
    );
    assert_eq!(
        12,
        album_event["data"]["tracks"]
            .as_array()
            .expect("tracks")
            .len(),
        "the album event lists all 12 tracks",
    );
    // A settle pass confirms no SECOND album event arrives late.
    let settled = settle_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&settled, TYPE_IMPORTED),
        "still exactly one album event after settling",
    );
    let _ = seeded.artist_id;
    storage.close().await;
}

#[tokio::test]
async fn an_imported_flac_records_the_flac_tier() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer (1997) [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-ok", "OK Computer", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-ok",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let qualities: Vec<Option<QualityTier>> = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("the landed file reads back")
        .into_iter()
        .map(|file| file.quality)
        .collect();
    assert_eq!(
        vec![Some(QualityTier::Flac)],
        qualities,
        "the landed FLAC is recorded as Flac",
    );
    storage.close().await;
}

// A pack download whose `content_path` holds the wanted album's folder
// ALONGSIDE a sibling album's folder imports ONLY the wanted album — the sibling
// (a different, unmonitored release group) resolves to no album and is a
// `NoTrackMatch`, never landed. This is the tag-driven import's structural fence:
// even if the per-file-priority selection left sibling files on disk, they cannot
// be mis-claimed as the wanted album. Exactly one album `imported.v1` fires.
#[tokio::test]
async fn pack_content_path_with_a_sibling_album_imports_only_the_wanted_album() {
    const SIBLING_RG: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=3)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;

    // The download is a discography pack: the wanted album's folder plus a sibling
    // album folder tagged with an UNSEEDED release group.
    let (_dl, pack_root) = release_dir("Radiohead Discography");
    for n in 1..=3 {
        write_flac(
            &pack_root.join(format!("OK Computer (1997)/{n:02} Track {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Track {n}"))),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    for n in 1..=2 {
        write_flac(
            &pack_root.join(format!("Kid A (2000)/{n:02} Sibling {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Sibling {n}"))),
                artist: Some("Radiohead"),
                album: Some("Kid A"),
                album_artist: Some("Radiohead"),
                release_group: Some(SIBLING_RG),
                ..AudioTags::default()
            },
        );
    }

    let client = FakeDownloadClient::completed("hash-pack", "Radiohead Discography", pack_root);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-pack",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let imported = outcomes
        .iter()
        .filter(|o| matches!(o, MusicImportOutcome::Imported { .. }))
        .count();
    let no_match = outcomes
        .iter()
        .filter(|o| matches!(o, MusicImportOutcome::NoTrackMatch { .. }))
        .count();
    assert_eq!(
        3, imported,
        "only the wanted album's three tracks import: {outcomes:?}"
    );
    assert_eq!(
        2, no_match,
        "the sibling album's files are NoTrackMatch, not landed: {outcomes:?}"
    );

    // Every wanted track landed one file; the sibling polluted nothing.
    for &track_id in &seeded.track_ids {
        assert_eq!(
            1,
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .len(),
        );
    }

    // Exactly one album imported.v1 — for the wanted album — and no partial.
    let events = collect_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "one album event: {events:#?}"
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "no partial event");
    let album_event = events
        .iter()
        .find(|e| e["type"].as_str() == Some(TYPE_IMPORTED))
        .expect("imported event");
    assert_eq!(
        format!("mb_id:{ALBUM_RG}"),
        album_event["subject"].as_str().expect("subject"),
        "the event is for the wanted album, not the sibling",
    );
    storage.close().await;
}

#[tokio::test]
async fn two_disc_album_derives_disc_from_folders() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "The Beatles",
        "The Beatles",
        1968,
        &[(1, 1, "Back in the USSR"), (2, 1, "Birthday")],
    )
    .await;

    let (_dl, dir) = release_dir("The Beatles (1968) [FLAC]");
    // Filenames carry NO disc number — only the bare track number — and NO disc
    // tag. The disc must come from the enclosing Disc N/ folder.
    write_flac(
        &dir.join("Disc 1").join("01 Back in the USSR.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Back in the USSR"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("Disc 2").join("01 Birthday.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Birthday"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-beatles", "The Beatles", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-beatles",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "both discs imported (no UNIQUE collision): {outcomes:?}",
    );

    let d1 = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("d1");
    let d2 = storage
        .track_files()
        .by_track(seeded.track_ids[1])
        .await
        .expect("d2");
    assert!(
        d1[0].path.ends_with("/01-01 - Back in the USSR.flac"),
        "disc 1 path carries the DD-TT segment: {}",
        d1[0].path,
    );
    assert!(
        d2[0].path.ends_with("/02-01 - Birthday.flac"),
        "disc 2 path carries the DD-TT segment: {}",
        d2[0].path,
    );
    assert_ne!(d1[0].path, d2[0].path, "the two discs do not collide");

    let events = collect_events(&server, 1).await;
    assert_eq!(1, count_of_type(&events, TYPE_IMPORTED), "one album event");
    storage.close().await;
}

#[tokio::test]
async fn compilation_lands_under_compilations_with_per_track_artist() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        VARIOUS_ARTISTS_MBID,
        "Various Artists",
        "Now 2020",
        2020,
        &[(1, 1, "A Hit"), (1, 2, "Another Hit")],
    )
    .await;

    let (_dl, dir) = release_dir("Now 2020 [FLAC]");
    write_flac(
        &dir.join("01 A Hit.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("A Hit"),
            artist: Some("First Band"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("02 Another Hit.flac"),
        &AudioTags {
            track: Some(2),
            title: Some("Another Hit"),
            artist: Some("Second Band"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-comp", "Now 2020", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-comp",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());

    let f1 = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("t1");
    // Under Compilations/, NOT under the artist folder; per-track artist in the
    // file name; the album folder uses the album title, never the per-track
    // artist.
    assert!(
        f1[0].path.contains("/Compilations/Now 2020 (2020)/"),
        "files under Compilations/<album>: {}",
        f1[0].path,
    );
    assert!(
        f1[0].path.ends_with("/01 - First Band - A Hit.flac"),
        "per-track artist appears in the file name: {}",
        f1[0].path,
    );
    assert!(
        !f1[0].path.contains("/First Band/"),
        "the per-track artist is NOT a folder: {}",
        f1[0].path,
    );

    let events = collect_events(&server, 1).await;
    let event = events
        .iter()
        .find(|e| e["type"].as_str() == Some(TYPE_IMPORTED))
        .expect("imported event");
    assert!(
        event["data"]["compilation"].as_bool().expect("compilation"),
        "the album event marks the compilation flag",
    );
    assert_eq!(
        "First Band",
        event["data"]["tracks"][0]["artist"]
            .as_str()
            .expect("per-track artist"),
        "the compilation payload carries the per-track artist",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_compilation_disc_two_track_lands_numbered_by_disc_under_its_track_artist() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        VARIOUS_ARTISTS_MBID,
        "Various Artists",
        "Now 2021",
        2021,
        &[(1, 1, "Opener"), (2, 3, "A Hit"), (2, 4, "Another Hit")],
    )
    .await;

    let (_dl, dir) = release_dir("Now 2021 [FLAC]");
    write_flac(
        &dir.join("203 A Hit.flac"),
        &AudioTags {
            disc: Some(2),
            track: Some(3),
            title: Some("A Hit"),
            artist: Some("Some Band"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("204 Another Hit.flac"),
        &AudioTags {
            disc: Some(2),
            track: Some(4),
            title: Some("Another Hit"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-comp-2", "Now 2021", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-comp-2",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let mut landed = Vec::new();
    for track_id in &seeded.track_ids[1..] {
        let files = storage
            .track_files()
            .by_track(*track_id)
            .await
            .expect("files read");
        landed.extend(files.into_iter().map(|file| file.path));
    }
    assert_eq!(
        vec![
            format!("{root}/Compilations/Now 2021 (2021)/02-03 - Some Band - A Hit.flac"),
            format!(
                "{root}/Compilations/Now 2021 (2021)/02-04 - Various Artists - Another Hit.flac"
            ),
        ],
        landed,
    );
    storage.close().await;
}

#[tokio::test]
async fn non_compilation_files_under_album_artist_ignoring_track_tag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            // A stray different artist tag (e.g. a featured-guest tag) must NOT
            // change the folder for a single-artist album.
            artist: Some("Featured Guest"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-ra", "OK Computer", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-ra",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert!(
        files[0].path.contains("/Radiohead/OK Computer (1997)/"),
        "filed under the album artist, not the track tag: {}",
        files[0].path,
    );
    assert!(
        files[0].path.ends_with("/01 - Airbag.flac"),
        "no per-track artist in a non-compilation name: {}",
        files[0].path,
    );
    assert!(
        !files[0].path.contains("Featured Guest"),
        "the differing artist tag is ignored entirely: {}",
        files[0].path,
    );
    storage.close().await;
}

#[tokio::test]
async fn partial_album_emits_partial_event_with_missing_and_no_full_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=12)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;

    // Only 11 of the 12 files are present (track 7 is missing).
    let (_dl, dir) = release_dir("OK Computer (incomplete) [FLAC]");
    for n in 1..=12 {
        if n == 7 {
            continue;
        }
        write_flac(
            &dir.join(format!("{n:02} Track {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Track {n}"))),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-partial", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-partial",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(11, outcomes.len(), "eleven files landed");

    let events = collect_events(&server, 1).await;
    assert_eq!(
        0,
        count_of_type(&events, TYPE_IMPORTED),
        "a partial album does NOT fire the full imported.v1: {events:#?}",
    );
    assert_eq!(
        1,
        count_of_type(&events, TYPE_PARTIAL),
        "exactly one imported_partial.v1",
    );
    let partial = events
        .iter()
        .find(|e| e["type"].as_str() == Some(TYPE_PARTIAL))
        .expect("partial event");
    let missing = partial["data"]["missing"].as_array().expect("missing");
    assert_eq!(1, missing.len(), "one track missing");
    assert_eq!(
        7,
        missing[0]["track"].as_i64().expect("missing track number"),
        "track 7 is the missing slot",
    );
    assert_eq!(
        11,
        partial["data"]["tracks"].as_array().expect("tracks").len(),
        "the partial event lists the 11 that landed",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_missing_only_an_optional_track_imports_in_full() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=3)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;
    storage
        .tracks()
        .mark_edition_extras(seeded.album_id, &[seeded.track_ids[2]], at(4_000))
        .await
        .expect("mark track 3 optional");
    let (_dl, dir) = release_dir("OK Computer (standard) [FLAC]");
    for n in 1..=2 {
        write_flac(
            &dir.join(format!("{n:02} Track {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Track {n}"))),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-standard", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-standard",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let events = collect_events(&server, 1).await;
    assert_eq!(
        (1, 0),
        (
            count_of_type(&events, TYPE_IMPORTED),
            count_of_type(&events, TYPE_PARTIAL),
        ),
        "every wanted track landed, so the album imported in full: {events:#?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn rerun_over_imported_files_skips_all_with_no_duplicate_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("02 Paranoid Android.flac"),
        &AudioTags {
            track: Some(2),
            title: Some("Paranoid Android"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-rerun", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    // First run: both land.
    let first = pipeline
        .on_download_complete(
            &client,
            "hash-rerun",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("first import");
    assert!(
        first
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "first run imports both",
    );

    // Second run over the same (now-imported) files: all skipped, no abort.
    let second = pipeline
        .on_download_complete(
            &client,
            "hash-rerun",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("second import does not abort");
    assert_eq!(2, second.len());
    assert!(
        second
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::SkippedIdentical { .. })),
        "the re-run skips every track (idempotent): {second:?}",
    );

    // The re-run lands nothing new, so the only album event is the first
    // run's, and it is never a partial.
    collect_events(&server, 1).await;
    let events = settle_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "one album event for the run that imported, none for the re-run: {events:#?}",
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "never partial");
    storage.close().await;
}

#[tokio::test]
async fn file_with_no_track_number_is_no_track_match_and_does_not_abort_siblings() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    // A stray file with NO track tag and an un-numbered name — unresolvable.
    write_flac(
        &dir.join("hidden track.flac"),
        &AudioTags {
            title: Some("Hidden"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    // A good sibling that must still land.
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-notrack", "OK Computer", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-notrack",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import does not abort on the unresolvable file");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, MusicImportOutcome::NoTrackMatch { .. })),
        "the un-numbered file is a NoTrackMatch: {outcomes:?}",
    );
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "the good sibling still imports: {outcomes:?}",
    );

    // The good track landed; nothing landed at track 0 (no such track exists).
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the resolvable track landed");
    // No track 0 row was invented.
    assert!(
        !storage
            .tracks()
            .by_album(seeded.album_id)
            .await
            .expect("tracks")
            .iter()
            .any(|track| (track.disc_number, track.track_number) == (1, 0)),
        "the pipeline never created a track-0 row",
    );
    storage.close().await;
}

#[tokio::test]
async fn two_files_same_disc_track_reject_deterministically_no_overwrite() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    // Two files both claiming disc 1 / track 1, with DIFFERENT byte content (a
    // different title makes the tagged bytes differ). Sorted order makes the
    // first deterministic; the second collides.
    write_flac(
        &dir.join("01a Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("01b Airbag Alt.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag Alternate Mix With Different Bytes"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-dup", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-dup",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());
    let imported = outcomes
        .iter()
        .filter(|o| matches!(o, MusicImportOutcome::Imported { .. }))
        .count();
    let conflicts = outcomes
        .iter()
        .filter(|o| matches!(o, MusicImportOutcome::Conflict { .. }))
        .count();
    assert_eq!(1, imported, "exactly one of the two lands: {outcomes:?}");
    assert_eq!(
        1, conflicts,
        "the second file at the same slot is a conflict, not an overwrite: {outcomes:?}",
    );

    // Exactly one file row at the slot — the destination was never overwritten.
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(
        1,
        files.len(),
        "the slot holds exactly one file (no overwrite)",
    );
    // A Failed history row records the conflict.
    let history = storage
        .track_history()
        .by_track(seeded.track_ids[0])
        .await
        .expect("history");
    assert!(
        history.iter().any(|h| h.kind == TrackHistoryKind::Failed),
        "a Failed history row records the conflict: {history:?}",
    );

    // The conflict fired a track-import-conflict event (album-subject scoped),
    // alongside the album's import event (the album is complete: its one track
    // landed). The conflict and the album event are distinct types.
    let events = collect_events(&server, 2).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_CONFLICT),
        "the second-file collision emits one conflict event: {events:#?}",
    );
    let conflict = events
        .iter()
        .find(|e| e["type"].as_str() == Some(TYPE_CONFLICT))
        .expect("conflict event");
    assert_eq!(
        format!("mb_id:{ALBUM_RG}"),
        conflict["subject"].as_str().expect("subject"),
        "the conflict is album-subject scoped",
    );
    storage.close().await;
}

// The pass's `now` carries sub-second precision the stored `imported_at` of the row its first file wrote does not, and that row is still this pass's.
#[tokio::test]
async fn two_files_of_one_download_on_one_track_conflict_under_a_sub_second_clock() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    for (name, title) in [
        ("01a Airbag.flac", "Airbag"),
        (
            "01b Airbag Alt.flac",
            "Airbag Alternate Mix With Different Bytes",
        ),
    ] {
        write_flac(
            &dir.join(name),
            &AudioTags {
                track: Some(1),
                title: Some(title),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-dup", "OK Computer", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-dup",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000) + SignedDuration::from_millis(500),
        )
        .await
        .expect("import");

    assert!(
        matches!(
            outcomes.as_slice(),
            [
                MusicImportOutcome::Imported { .. },
                MusicImportOutcome::Conflict { .. }
            ]
        ),
        "the first file lands and the second conflicts: {outcomes:?}",
    );
    assert_eq!(
        1,
        conflict_history_rows(&storage, seeded.track_ids[0]).await,
        "the conflict is recorded",
    );
    storage.close().await;
}

async fn conflict_history_rows(storage: &Storage, track_id: i64) -> usize {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .into_iter()
        .filter(|history| {
            history.kind == TrackHistoryKind::Failed
                && history
                    .release_title
                    .as_deref()
                    .is_some_and(|title| title.starts_with("import conflict:"))
        })
        .count()
}

// A destination whose bytes never match its source re-conflicts on every poll tick — here another track's recorded file holds it, so source bytes != destination bytes forever.
#[tokio::test]
async fn a_repeated_import_conflict_records_once_then_dedupes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")],
    )
    .await;
    let track_id = seeded.track_ids[0];
    let dest = format!("{root}/Radiohead/OK Computer (1997)/01 - Airbag.flac");
    hold_destination_for_track(&storage, &dest, seeded.track_ids[1]).await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-held", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    // Tick 1: the import conflicts and records it exactly once.
    let first = pipeline
        .on_download_complete(
            &client,
            "hash-held",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("first import");
    assert!(
        matches!(first.as_slice(), [MusicImportOutcome::Conflict { .. }]),
        "the held destination conflicts: {first:?}",
    );
    assert_eq!(
        1,
        conflict_history_rows(&storage, track_id).await,
        "tick 1 records exactly one conflict row",
    );

    // Ticks 2 and 3: the identical conflict is deduped — the outcome is still a
    // Conflict (never an overwrite) but NO new history row is written.
    for tick in [7_000, 8_000] {
        let outcomes = pipeline
            .on_download_complete(
                &client,
                "hash-held",
                &AlbumMatchHint::default(),
                Listings::StoredOnly,
                at(tick),
            )
            .await
            .expect("repeat import");
        assert!(
            matches!(outcomes.as_slice(), [MusicImportOutcome::Conflict { .. }]),
            "still a conflict outcome, never an overwrite: {outcomes:?}",
        );
    }
    assert_eq!(
        1,
        conflict_history_rows(&storage, track_id).await,
        "later ticks add NO conflict rows — the 609k-row spam is gone",
    );

    // The conflict event is published exactly once too (the same dedup guard),
    // not once per tick. Wait for it to deliver, then settle to catch a duplicate.
    let mut events = collect_events(&server, 1).await;
    while count_of_type(&events, TYPE_CONFLICT) == 0 {
        events = collect_events(&server, events.len() + 1).await;
    }
    let events = settle_events(&server, events.len()).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_CONFLICT),
        "exactly one conflict event across every tick: {events:#?}",
    );
    storage.close().await;
}

// A re-import of a completed-but-seeding torrent whose hardlinked library copy is already recorded must short-circuit to `SkippedIdentical` via the cheap inode fast-path WITHOUT a whole-file byte compare.
#[tokio::test]
async fn recorded_hardlink_reimport_skips_via_inode_fast_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-rec", "OK Computer", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let first = pipeline
        .on_download_complete(
            &client,
            "hash-rec",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("first import");
    let MusicImportOutcome::Imported { landed, .. } = &first[0] else {
        panic!("expected Imported, got {:?}", first[0]);
    };
    let dest = landed.path.clone();
    let dest_before = std::fs::read(&dest).expect("read landed dest");

    // Re-run the same completed download: destination is the hardlinked copy
    // (same inode as the still-seeding source), so the recorded row + inode
    // identity skip it without comparing bytes.
    let second = pipeline
        .on_download_complete(
            &client,
            "hash-rec",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("second import");
    assert!(
        matches!(&second[0], MusicImportOutcome::SkippedIdentical { .. }),
        "a recorded hardlinked re-import is an idempotent skip: {:?}",
        second[0],
    );
    assert_eq!(
        dest_before,
        std::fs::read(&dest).expect("read dest after skip"),
        "the skip never touches the destination",
    );
    storage.close().await;
}

const AIRBAG_AND_PARANOID: &[TrackSpec] = &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")];

fn album_tags(track: u32, title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        title: Some(title),
        release_group: Some(ALBUM_RG),
        ..AudioTags::default()
    }
}

async fn import_download(
    storage: &Storage,
    bus: &EventBus,
    album_id: i64,
    dir: PathBuf,
) -> Vec<MusicImportOutcome> {
    let client = FakeDownloadClient::completed("hash-held", "OK Computer", dir);
    let hint = AlbumMatchHint {
        album_id: Some(album_id),
        grab_id: None,
    };
    MusicImportPipeline::new(storage, bus, &[], AdoptionLock::default())
        .on_download_complete(&client, "hash-held", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("import")
}

#[tokio::test]
async fn a_download_never_records_a_second_file_on_a_track_that_holds_one() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        AIRBAG_AND_PARANOID,
    )
    .await;
    let held =
        format!("{root}/Radiohead/OK Computer/Radiohead - OK Computer - 02 - Paranoid Android.mp3");
    hold_destination_for_track(&storage, &held, seeded.track_ids[1]).await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(&dir.join("01 Airbag.flac"), &album_tags(1, "Airbag"));
    let paranoid = dir.join("02 Paranoid Android.flac");
    write_flac(&paranoid, &album_tags(2, "Paranoid Android"));
    let (bus, _disp) = common::quiet_bus();

    let outcomes = import_download(&storage, &bus, seeded.album_id, dir).await;

    assert_eq!(
        (
            vec![Some(seeded.track_ids[0]), None],
            Some(&MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[1],
                source: paranoid.display().to_string(),
                duration_ms: None,
                held: true,
            }),
            vec![held],
            false,
        ),
        (
            landed_tracks(&outcomes),
            outcomes.get(1),
            track_files::recorded(&storage, seeded.track_ids[1]).await,
            Path::new(&format!(
                "{root}/Radiohead/OK Computer (1997)/02 - Paranoid Android.flac"
            ))
            .exists(),
        ),
        "track 1 lands; track 2 keeps its file and the download's copy is never placed: \
         {outcomes:?}",
    );
    storage.close().await;
}

// Two formats of one track in one download record one file: they are twins, so
// the first stands and the other yields to it.
#[tokio::test]
async fn two_formats_of_one_track_in_one_download_record_one_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer [FLAC + MP3]");
    write_flac(&dir.join("01 Airbag.flac"), &album_tags(1, "Airbag"));
    let mp3 = dir.join("01 Airbag.mp3");
    // As long as the track, so its length lets it claim the track.
    media_files::write_tagged(
        &mp3,
        &media_files::mp3(Duration::from_secs(200), 320, 0).expect("an MP3 stream"),
        TagType::Id3v2,
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            ..AudioTags::default()
        },
    );
    let (bus, _disp) = common::quiet_bus();

    let outcomes = import_download(&storage, &bus, seeded.album_id, dir).await;

    assert_eq!(
        (
            vec![Some(seeded.track_ids[0]), None],
            Some(&MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[0],
                source: mp3.display().to_string(),
                duration_ms: Some(199_993),
                held: false,
            }),
            vec![format!(
                "{root}/Radiohead/OK Computer (1997)/01 - Airbag.flac"
            )],
        ),
        (
            landed_tracks(&outcomes),
            outcomes.get(1),
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "the FLAC lands and the MP3 of the same track records nothing: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_identical_orphan_at_a_held_tracks_destination_is_not_recorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let held = format!("{root}/Radiohead/OK Computer/01 Airbag.mp3");
    hold_destination_for_track(&storage, &held, seeded.track_ids[0]).await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    let source = dir.join("01 Airbag.flac");
    write_flac(&source, &album_tags(1, "Airbag"));
    let orphan = PathBuf::from(format!(
        "{root}/Radiohead/OK Computer (1997)/01 - Airbag.flac"
    ));
    std::fs::create_dir_all(orphan.parent().expect("destination folder"))
        .expect("mkdir destination folder");
    std::fs::copy(&source, &orphan).expect("copy the orphan into place");
    let (bus, _disp) = common::quiet_bus();

    let outcomes = import_download(&storage, &bus, seeded.album_id, dir).await;

    assert_eq!(
        (
            vec![MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[0],
                source: source.display().to_string(),
                duration_ms: None,
                held: true,
            }],
            vec![held],
        ),
        (
            outcomes,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "the orphan stays unrecorded and the track keeps the file it holds",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_destination_recorded_for_another_track_is_a_conflict_not_a_skip() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        AIRBAG_AND_PARANOID,
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    let source = dir.join("01 Airbag.flac");
    write_flac(&source, &album_tags(1, "Airbag"));
    let destination = format!("{root}/Radiohead/OK Computer (1997)/01 - Airbag.flac");
    std::fs::create_dir_all(
        Path::new(&destination)
            .parent()
            .expect("destination folder"),
    )
    .expect("mkdir destination folder");
    std::fs::copy(&source, &destination).expect("copy the download's bytes into place");
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[1],
            destination.clone(),
            1,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the destination on track 2");
    let (bus, _disp) = common::quiet_bus();

    let outcomes = import_download(&storage, &bus, seeded.album_id, dir).await;

    assert_eq!(
        (
            vec![MusicImportOutcome::Conflict {
                album_id: seeded.album_id,
                source: source.display().to_string(),
                destination: destination.clone(),
            }],
            Vec::<String>::new(),
            vec![destination],
        ),
        (
            outcomes,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
            track_files::recorded(&storage, seeded.track_ids[1]).await,
        ),
        "the import never takes another track's file for its own",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_download_filling_the_last_missing_track_emits_the_full_album_event() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        AIRBAG_AND_PARANOID,
    )
    .await;
    hold_destination_for_track(
        &storage,
        &format!("{root}/Radiohead/OK Computer/02 Paranoid Android.mp3"),
        seeded.track_ids[1],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(&dir.join("01 Airbag.flac"), &album_tags(1, "Airbag"));
    let (server, bus, _disp) = event_capture().await;

    import_download(&storage, &bus, seeded.album_id, dir).await;

    let events = collect_events(&server, 1).await;
    assert_eq!(
        (1, 0),
        (
            count_of_type(&events, TYPE_IMPORTED),
            count_of_type(&events, TYPE_PARTIAL),
        ),
        "every wanted track holds a file after the import: {events:#?}",
    );
    storage.close().await;
}

// The folder is authoritative only over a MISSING tag.
#[tokio::test]
async fn present_disc_tag_overrides_the_enclosing_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Multi",
        "Discs",
        2001,
        &[(2, 5, "On Disc Two")],
    )
    .await;

    // The file sits in a "Disc 1/" folder but its TAG says disc 2 — the tag wins.
    let (_dl, dir) = release_dir("Discs [FLAC]");
    write_flac(
        &dir.join("Disc 1").join("05 On Disc Two.flac"),
        &AudioTags {
            disc: Some(2),
            track: Some(5),
            title: Some("On Disc Two"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-disctag", "Discs", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-disctag",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert!(
        matches!(outcomes[0], MusicImportOutcome::Imported { .. }),
        "the disc-2 tag resolves the disc-2 track even inside Disc 1/: {outcomes:?}",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the disc-2 track landed");
    assert!(
        files[0].path.ends_with("/02-05 - On Disc Two.flac"),
        "the disc-2 tag (not the Disc 1/ folder) drives the 02-05 slot: {}",
        files[0].path,
    );
    storage.close().await;
}

#[tokio::test]
async fn plain_id3_no_mb_tag_matches_by_track_number_and_disc() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=10)
        .map(|n| (1u16, n, leak(format!("Song {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Boards of Canada",
        "Music Has the Right to Children",
        1998,
        &tracks,
    )
    .await;

    let (_dl, dir) = release_dir("Boards of Canada - MHTRTC (1998) [MP3]");
    for n in 1..=10 {
        write_flac(
            // A plain rip: album + album-artist + track + title tags, but the
            // MusicBrainz release-group tag is ABSENT.
            &dir.join(format!("{n:02} Song {n}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(leak(format!("Song {n}"))),
                album: Some("Music Has the Right to Children"),
                album_artist: Some("Boards of Canada"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-plain", "MHTRTC", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-plain",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(10, outcomes.len(), "ten files processed");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "every plain-ID3 file matched its track via the fallback: {outcomes:?}",
    );

    for (idx, &track_id) in seeded.track_ids.iter().enumerate() {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "track {} has one file", idx + 1);
        let expected = format!(
            "{root}/Boards of Canada/Music Has the Right to Children (1998)/{:02} - Song {}.flac",
            idx + 1,
            idx + 1
        );
        assert_eq!(expected, files[0].path, "Lidarr-standard single-disc path");
    }

    let events = collect_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "exactly one album imported.v1: {events:#?}",
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "no partial event");
    storage.close().await;
}

// The leading `NN` in the file name resolves the slot, title tag is the tie-break.
#[tokio::test]
async fn plain_id3_no_track_tag_matches_by_filename_track_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Aphex Twin",
        "Selected Ambient Works",
        1992,
        &[(1, 1, "Xtal"), (1, 2, "Tha")],
    )
    .await;

    let (_dl, dir) = release_dir("Aphex Twin - SAW [FLAC]");
    // No track tag at all — only the leading filename number resolves the slot.
    write_flac(
        &dir.join("01 - Xtal.flac"),
        &AudioTags {
            title: Some("Xtal"),
            album: Some("Selected Ambient Works"),
            album_artist: Some("Aphex Twin"),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("02 - Tha.flac"),
        &AudioTags {
            title: Some("Tha"),
            album: Some("Selected Ambient Works"),
            album_artist: Some("Aphex Twin"),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-fn", "SAW", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-fn",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "both files matched by filename track number: {outcomes:?}",
    );
    for &track_id in &seeded.track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "each track landed exactly one file");
    }
    storage.close().await;
}

// The strict path is never bypassed when the tag is present.
#[tokio::test]
async fn present_mb_tag_uses_strict_path_not_the_id3_fallback() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            // Misleading plain-ID3 album/artist that the fallback would resolve
            // to nothing — the strict mb tag must win and match OK Computer.
            album: Some("Some Other Album Not In The Library"),
            album_artist: Some("Some Other Artist"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-strict", "OK Computer", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-strict",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert!(
        matches!(outcomes[0], MusicImportOutcome::Imported { .. }),
        "the mb-tag strict path matched OK Computer despite misleading ID3: {outcomes:?}",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert!(
        files[0].path.contains("/Radiohead/OK Computer (1997)/"),
        "filed under the mb-tag album, not the ID3 fallback: {}",
        files[0].path,
    );
    storage.close().await;
}

// The wrong-album guard is album resolution by tag.
#[tokio::test]
async fn plain_id3_wrong_album_does_not_match() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")],
    )
    .await;

    let (_dl, dir) = release_dir("Wrong Album [FLAC]");
    // Plain ID3 naming an album + artist that are NOT in the library, but the
    // track numbers (1, 2) DO overlap OK Computer's slots. Without a real album
    // match these must NOT land on OK Computer.
    write_flac(
        &dir.join("01 Some Song.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Some Song"),
            album: Some("A Completely Different Album"),
            album_artist: Some("A Completely Different Artist"),
            ..AudioTags::default()
        },
    );
    write_flac(
        &dir.join("02 Another Song.flac"),
        &AudioTags {
            track: Some(2),
            title: Some("Another Song"),
            album: Some("A Completely Different Album"),
            album_artist: Some("A Completely Different Artist"),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-wrong", "Wrong Album", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-wrong",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import does not abort on the wrong-album set");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::NoTrackMatch { .. })),
        "a wrong-album plain-ID3 set matches nothing: {outcomes:?}",
    );
    // Nothing landed on OK Computer's slots.
    for &track_id in &seeded.track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert!(
            files.is_empty(),
            "no stray file landed on the real album's slots",
        );
    }
    storage.close().await;
}

// Tag-driven album matching would fail on the suffix; the typed target skips it and loads the album by id.
#[tokio::test]
async fn typed_target_lands_album_despite_divergent_album_tag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Brock Berrigan",
        "Early Days",
        2013,
        &[(1, 1, "Intro"), (1, 2, "Sunday Sway")],
    )
    .await;

    let (_dl, dir) = release_dir("Brock Berrigan - Early Days (2011-2013) [FLAC]");
    for (n, title) in [(1u32, "Intro"), (2, "Sunday Sway")] {
        write_flac(
            &dir.join(format!("{n:02} {title}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(title),
                // The album tag carries a year-range suffix the DB title lacks.
                album: Some("Early Days (2011-2013)"),
                album_artist: Some("Brock Berrigan"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-early", "Early Days", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-early",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "the typed target landed both tracks despite the album-tag suffix: {outcomes:?}",
    );
    for &track_id in &seeded.track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "each target track landed one file");
    }
    storage.close().await;
}

#[tokio::test]
async fn a_grabbed_album_download_links_every_track_file_to_the_grab() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Brock Berrigan",
        "Early Days",
        2013,
        &[(1, 1, "Intro"), (1, 2, "Sunday Sway")],
    )
    .await;
    let grab_id = album_grab(&storage, seeded.album_id, "hash-early").await;
    let (_dl, dir) = release_dir("Brock Berrigan - Early Days [FLAC]");
    for (n, title) in [(1u32, "Intro"), (2, "Sunday Sway")] {
        write_flac(
            &dir.join(format!("{n:02} {title}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(title),
                album: Some("Early Days"),
                album_artist: Some("Brock Berrigan"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-early", "Early Days", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .on_download_complete(
            &client,
            "hash-early",
            &AlbumMatchHint {
                album_id: Some(seeded.album_id),
                grab_id: Some(grab_id),
            },
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![(Some(grab_id), 5_000); 2],
        track_file_grab_links(&storage).await,
        "every track file the download lands records its grab, stamped at the import",
    );
    storage.close().await;
}

// The typed target is what changes the outcome, not a loosening of tag matching.
#[tokio::test]
async fn untargeted_download_still_mismatches_on_a_divergent_album_tag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Brock Berrigan",
        "Early Days",
        2013,
        &[(1, 1, "Intro"), (1, 2, "Sunday Sway")],
    )
    .await;

    let (_dl, dir) = release_dir("Brock Berrigan - Early Days (2011-2013) [FLAC]");
    for (n, title) in [(1u32, "Intro"), (2, "Sunday Sway")] {
        write_flac(
            &dir.join(format!("{n:02} {title}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(title),
                album: Some("Early Days (2011-2013)"),
                album_artist: Some("Brock Berrigan"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-early-untargeted", "Early Days", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-early-untargeted",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import does not abort on the divergent-tag set");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::NoTrackMatch { .. })),
        "without a typed target the year-range suffix still fails the album match: {outcomes:?}",
    );
    for &track_id in &seeded.track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert!(
            files.is_empty(),
            "an untargeted divergent-tag rip lands nothing"
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn typed_target_lands_session_suffixed_titles_at_their_numbers() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let slots: [TrackSpec; 4] = [
        (1, 1, "At Peace With It"),
        (1, 2, "My Favorites"),
        (1, 3, "Nostalgical Pt 1"),
        (1, 4, "Nostalgical Pt 2"),
    ];
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Es-K",
        "At Peace With It",
        2022,
        &slots,
    )
    .await;

    let (_dl, dir) = release_dir("2022 - At Peace With It");
    let tags = [
        "At Peace With It (120321_01)",
        "My Favorites (122021_TRC8)",
        "Nostalgical Pt 1 (111421_03)",
        "Nostalgical Pt 2 (111521_02)",
    ];
    for (n, title) in (1u32..).zip(tags) {
        write_flac(
            &dir.join(format!("Es-K - At Peace With It - {n:02} {title}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(title),
                album: Some("At Peace With It"),
                album_artist: Some("Es-K"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-peace", "At Peace With It", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-peace",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(4, outcomes.len(), "one outcome per downloaded file");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "every session-suffixed file landed at its own number: {outcomes:?}",
    );
    for (&track_id, &(_, number, title)) in seeded.track_ids.iter().zip(&slots) {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(
            vec![format!(
                "{root}/Es-K/At Peace With It (2022)/{number:02} - {title}.flac"
            )],
            // Paths only: `id`, `size_bytes`, `quality`, `parsed` and `imported_at` are omitted.
            files.into_iter().map(|f| f.path).collect::<Vec<_>>(),
            "track {number} landed once, named by its MusicBrainz title",
        );
    }
    let events = collect_events(&server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "the album is complete: {events:#?}",
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "no partial event");
    storage.close().await;
}

// The decorated title agrees only once its trailing credit is set aside, so it yields the slot to the exact sibling — even though it sorts first.
#[tokio::test]
async fn a_decorated_file_yields_its_slot_to_an_exact_sibling() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Goldie",
        "Alpha Omega",
        2025,
        &[(1, 1, "Mercury"), (1, 2, "Siamese Ghost")],
    )
    .await;

    let (_dl, dir) = release_dir("Goldie - Alpha Omega [FLAC]");
    let decorated = dir.join("02a Siamese Ghost (Rufige Kru vs Submotive).flac");
    let exact = dir.join("02b Siamese Ghost.flac");
    for (path, title) in [
        (&decorated, "Siamese Ghost (Rufige Kru vs Submotive)"),
        (&exact, "Siamese Ghost"),
    ] {
        write_flac(
            path,
            &AudioTags {
                track: Some(2),
                title: Some(title),
                album: Some("Alpha Omega"),
                album_artist: Some("Goldie"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-twins", "Alpha Omega", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-twins",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len(), "both files reported, in directory order");
    assert_eq!(
        MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[1],
            source: decorated.display().to_string(),
            duration_ms: None,
            held: false,
        },
        outcomes[0],
        "the decorated title yields the slot its exact sibling claims",
    );
    assert!(
        matches!(outcomes[1], MusicImportOutcome::Imported { .. }),
        "the exact title lands: {outcomes:?}",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[1])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the slot is filled exactly once");
    assert_eq!(
        std::fs::read(&exact).expect("read exact source"),
        std::fs::read(&files[0].path).expect("read landed file"),
        "the landed file is the exact-title source",
    );
    let history = storage
        .track_history()
        .by_track(seeded.track_ids[1])
        .await
        .expect("history");
    assert!(
        history.iter().all(|h| h.kind != TrackHistoryKind::Failed),
        "no conflict is recorded for the yielded file: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn competing_decorated_files_leave_their_slot_empty() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Goldie",
        "Alpha Omega",
        2025,
        &[(1, 1, "Mercury"), (1, 2, "Siamese Ghost")],
    )
    .await;

    let (_dl, dir) = release_dir("Goldie - Alpha Omega [FLAC]");
    let remaster = dir.join("02a Siamese Ghost (2025 Remaster).flac");
    let credit = dir.join("02b Siamese Ghost (Rufige Kru vs Submotive).flac");
    for (path, title) in [
        (&remaster, "Siamese Ghost (2025 Remaster)"),
        (&credit, "Siamese Ghost (Rufige Kru vs Submotive)"),
    ] {
        write_flac(
            path,
            &AudioTags {
                track: Some(2),
                title: Some(title),
                album: Some("Alpha Omega"),
                album_artist: Some("Goldie"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-rivals", "Alpha Omega", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-rivals",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(
        vec![
            MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[1],
                source: remaster.display().to_string(),
                duration_ms: None,
                held: false,
            },
            MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[1],
                source: credit.display().to_string(),
                duration_ms: None,
                held: false,
            },
        ],
        outcomes,
        "both competing decorated claims yield",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[1])
        .await
        .expect("files");
    assert!(
        files.is_empty(),
        "the contested slot stays empty: {files:?}"
    );
    let history = storage
        .track_history()
        .by_track(seeded.track_ids[1])
        .await
        .expect("history");
    assert!(
        history.iter().all(|h| h.kind != TrackHistoryKind::Failed),
        "no conflict is recorded for either file: {history:?}",
    );
    storage.close().await;
}

// A version decoration is never set aside.
#[tokio::test]
async fn an_instrumental_edition_claimed_for_the_studio_album_lands_nothing() {
    assert_edition_lands_nothing(["Instrumental", "Instrumental", "Instrumental"]).await;
}

#[tokio::test]
async fn a_live_edition_claimed_for_the_studio_album_lands_nothing() {
    assert_edition_lands_nothing(["Live at Fabric", "Live at Fabric", "Live at Fabric"]).await;
}

#[tokio::test]
async fn a_remix_edition_claimed_for_the_studio_album_lands_nothing() {
    assert_edition_lands_nothing(["Four Tet Remix", "Dub Remix", "Kaskade Remix"]).await;
}

async fn assert_edition_lands_nothing(decorations: [&str; 3]) {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let studio: [TrackSpec; 3] = [(1, 1, "Sandcastles"), (1, 2, "Mercury"), (1, 3, "Spirits")];
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Goldie",
        "Alpha Omega",
        2025,
        &studio,
    )
    .await;

    let (_dl, dir) = release_dir("Goldie - Alpha Omega (Edition) [FLAC]");
    for (&(_, number, title), decoration) in studio.iter().zip(decorations) {
        let tagged = leak(format!("{title} ({decoration})"));
        write_flac(
            &dir.join(format!("{number:02} {tagged}.flac")),
            &AudioTags {
                track: Some(u32::from(number)),
                title: Some(tagged),
                album: Some("Alpha Omega"),
                album_artist: Some("Goldie"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-edition", "Alpha Omega", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-edition",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::NoTrackMatch { .. })),
        "no {decorations:?} file slots onto a studio track: {outcomes:?}",
    );
    for &track_id in &seeded.track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert!(
            files.is_empty(),
            "studio track {track_id} holds no edition file"
        );
    }
    let events = settle_events(&server, 0).await;
    assert_eq!(
        0,
        count_of_type(&events, TYPE_IMPORTED) + count_of_type(&events, TYPE_PARTIAL),
        "no album event for an edition that landed nothing: {events:#?}",
    );
    storage.close().await;
}

// The decoy is created FIRST so — `by_artist` orders by `(title, id)` — tag-driven matching finds the equal-title decoy first and, it being unmonitored, resolves to NOTHING.
#[tokio::test]
async fn typed_target_resolves_duplicate_album_rows_by_id() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_string_lossy().into_owned();
    let (album_id, track_ids) =
        seed_duplicate_point_pleasant(&storage, &root_path, "Brock Berrigan").await;

    let (_dl, dir) = release_dir("Brock Berrigan - Point Pleasant [FLAC]");
    for (n, title) in [(1u32, "Hazel"), (2, "Sundown")] {
        write_flac(
            &dir.join(format!("{n:02} {title}.flac")),
            &AudioTags {
                track: Some(n),
                title: Some(title),
                album: Some("Point Pleasant"),
                album_artist: Some("Brock Berrigan"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-dup-target", "Point Pleasant", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let hint = AlbumMatchHint {
        album_id: Some(album_id),
        grab_id: None,
    };
    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-dup-target",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    assert_eq!(2, outcomes.len());
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "the typed target resolved the duplicate rows and landed both tracks: {outcomes:?}",
    );
    // Files landed on the TARGET album's tracks; the decoy is trackless and the
    // one tag-driven matching would reach, so without the target nothing lands.
    for &track_id in &track_ids {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "each target track landed one file");
    }
    storage.close().await;
}

// The trackless, unmonitored decoy FIRST (lower id, so it wins the `(title, id)` tag-match ordering), then the monitored real album with two tracks.
async fn seed_duplicate_point_pleasant(
    storage: &Storage,
    root_path: &str,
    artist_name: &str,
) -> (i64, Vec<i64>) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: root_path.to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Lossless".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                upgrade_allowed: true,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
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
            mb_id: Some(cider_core::MbId::try_from(ARTIST_MB).expect("artist mbid")),
            name: artist_name.to_owned(),
            sort_name: artist_name.to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(2),
        })
        .await
        .expect("artist");
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "Point Pleasant".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("decoy album");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(cider_core::MbId::try_from(ALBUM_RG).expect("album rg")),
            title: "Point Pleasant".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(year_to_secs(2016))),
            monitored: true,
        })
        .await
        .expect("real album");
    let mut track_ids = Vec::with_capacity(2);
    for (disc, number, title) in [(1u16, 1u16, "Hazel"), (1, 2, "Sundown")] {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: disc,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        track_ids.push(track.id);
    }
    (album.id, track_ids)
}

// Test-only convenience; the leak is bounded by the test process lifetime.
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// The ignore verdict is reached from the file's tags and name alone — the size leg is consumed only once a file HAS matched a track — so a stray file that vanished or went unreadable between the directory walk and the per-file read cannot fail the whole pass.
#[tokio::test]
async fn rescan_ignores_an_unmatched_file_and_keeps_its_prunes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    std::fs::create_dir_all(&folder).expect("mkdir album folder");

    // A recorded row whose file is gone: the prune the pass commits BEFORE it
    // reaches the stray file below.
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            folder.join("01 - Airbag.flac").display().to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("seed a row whose file is missing");

    // A stray file in the album folder belonging to a different release: it
    // establishes no album identity, so it matches nothing.
    write_flac(
        &folder.join("99 Stray.flac"),
        &AudioTags {
            track: Some(99),
            title: Some("Stray"),
            album: Some("Some Other Record"),
            album_artist: Some("Some Other Artist"),
            ..AudioTags::default()
        },
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("an unmatched file must not fail the rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 1,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert!(files.is_empty(), "the pruned row stays pruned");
    storage.close().await;
}

// In the same transaction as the prune, so the album's history says why the track went missing.
#[tokio::test]
async fn rescan_prune_records_the_vanished_file_on_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    std::fs::create_dir_all(&folder).expect("mkdir album folder");
    let gone = folder.join("01 - Airbag.flac").display().to_string();
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            gone.clone(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("seed a row whose file is missing");

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 1,
            added: 0,
            ignored: 0,
            removed: 0,
        },
        summary,
        "the rescan prunes the vanished row and adds nothing",
    );
    // Deliberately partial: the insert-assigned `id` and the `track_id` the read
    // is keyed on are left out.
    let trail: Vec<_> = storage
        .track_history()
        .by_track(seeded.track_ids[0])
        .await
        .expect("the track's history reads back")
        .into_iter()
        .map(|row| (row.kind, row.release_title, row.created_at))
        .collect();
    assert_eq!(
        vec![(
            TrackHistoryKind::Deleted,
            Some(format!("file disappeared outside cider: {gone}")),
            at(10),
        )],
        trail,
        "the track records that its file disappeared outside cider",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_album_backfills_a_missing_cover_from_mb_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    // Null the derived cover, then create the on-disk
    // album folder so the rescan reaches the backfill without aborting.
    storage
        .albums()
        .set_cover_art_url(seeded.album_id, None)
        .await
        .expect("null cover");
    let folder = cider_import::album_destination_dir(
        std::path::Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    std::fs::create_dir_all(&folder).expect("mkdir album folder");

    cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    let album = storage
        .albums()
        .by_id(seeded.album_id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(
        Some(cider_core::release_group_cover_art_url(
            &cider_core::MbId::try_from(ALBUM_RG).expect("mbid")
        )),
        album.cover_art_url,
    );
}

#[tokio::test]
async fn rescan_records_only_the_exact_file_when_a_decorated_one_claims_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    let decorated = folder.join("01 - Airbag (120321_01).flac");
    let exact = folder.join("01 - Airbag.flac");
    for (path, title) in [(&decorated, "Airbag (120321_01)"), (&exact, "Airbag")] {
        write_flac(path, &rescan_fixture_tags(title));
    }

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 1,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the exact file is added and the decorated one ignored",
    );
    // Paths only: `id`, `size_bytes`, `quality`, `parsed` and `imported_at` are omitted.
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        vec![exact.display().to_string()],
        paths,
        "the track holds only the exact file",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_ignores_a_decorated_file_for_a_track_holding_a_kept_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    let kept = folder.join("01 - Airbag.flac");
    write_flac(&kept, &rescan_fixture_tags("Airbag"));
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            kept.display().to_string(),
            1,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the kept file");
    write_flac(
        &folder.join("01 - Airbag (120321_01).flac"),
        &rescan_fixture_tags("Airbag (120321_01)"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the decorated file is ignored and the kept row stays",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "the track still holds one file: {files:?}");
    storage.close().await;
}

#[tokio::test]
async fn rescan_ignores_an_as_written_file_for_a_track_holding_a_kept_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    let kept = folder.join("01 - Airbag.flac");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &kept,
        None,
        &rescan_fixture_tags("Airbag"),
    )
    .await;
    write_flac(
        &folder.join("01 Airbag.flac"),
        &rescan_fixture_tags("Airbag"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        (
            AlbumRescanSummary {
                pruned: 0,
                added: 0,
                ignored: 1,
                removed: 0,
            },
            vec![kept.display().to_string()],
        ),
        (
            summary,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "the second copy is ignored and the track keeps its one file",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_records_neither_of_two_as_written_files_for_one_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    write_flac(
        &folder.join("01 - Airbag.flac"),
        &rescan_fixture_tags("Airbag"),
    );
    write_flac(
        &folder.join("01 Airbag.flac"),
        &rescan_fixture_tags("Airbag"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        (
            AlbumRescanSummary {
                pruned: 0,
                added: 0,
                ignored: 2,
                removed: 0,
            },
            Vec::<String>::new(),
        ),
        (
            summary,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "neither copy of track 1 is recorded",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_ignores_a_decorated_file_for_a_track_whose_file_returns_before_the_prune() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    let returning = folder.join("01 - Airbag.flac");
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            returning.display().to_string(),
            1,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the file that is gone when the rescan probes it");
    write_flac(
        &folder.join("01 - Airbag (120321_01).flac"),
        &rescan_fixture_tags("Airbag (120321_01)"),
    );
    let hook = FileReturnsAfterProbe::new(returning.clone());

    let summary = {
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(hook.clone()));
        cider_import::rescan_album(&storage, seeded.album_id, at(10))
            .instrument(tracing::info_span!(FILE_RETURNS_SPAN))
            .await
            .expect("rescan")
    };

    assert!(
        hook.messages()
            .iter()
            .any(|message| message
                == "rescan left a track file no longer missing since it was probed"),
        "precondition: the file was back on disk when the prune probed it again",
    );
    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the decorated file is ignored and the returned row stays",
    );
    // Paths only: `id`, `size_bytes`, `quality`, `parsed` and `imported_at` are omitted.
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        vec![returning.display().to_string()],
        paths,
        "the track holds only its returned file",
    );
    storage.close().await;
}

const FILE_RETURNS_SPAN: &str = "file_returns";

// Its folder check is the first hop onto the blocking pool, its probe of the recorded row the second.
const PROBE_HOP: usize = 2;

// Tokio's default name for its blocking-pool threads.
const BLOCKING_POOL_THREAD: &str = "tokio-rt-worker";

// A blocking hop enters the caller's span on the pool thread, so the hops are counted by the exits of `FILE_RETURNS_SPAN` there (the database worker thread enters it too, and is not counted).
#[derive(Clone)]
struct FileReturnsAfterProbe {
    path: PathBuf,
    hops: Arc<AtomicUsize>,
    messages: Arc<Mutex<Vec<String>>>,
}

impl FileReturnsAfterProbe {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            hops: Arc::new(AtomicUsize::new(0)),
            messages: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn messages(&self) -> Vec<String> {
        self.messages.lock().expect("message lock").clone()
    }
}

struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        }
    }
}

impl<S> Layer<S> for FileReturnsAfterProbe
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor {
            message: String::new(),
        };
        event.record(&mut visitor);
        self.messages
            .lock()
            .expect("message lock")
            .push(visitor.message);
    }

    fn on_exit(&self, id: &Id, ctx: Context<'_, S>) {
        let pool_hop = std::thread::current().name() == Some(BLOCKING_POOL_THREAD)
            && ctx
                .span(id)
                .is_some_and(|span| span.name() == FILE_RETURNS_SPAN);
        if pool_hop && self.hops.fetch_add(1, Ordering::SeqCst) + 1 == PROBE_HOP {
            std::fs::write(&self.path, b"back").expect("the file returns to disk");
        }
    }
}

async fn album_grab(storage: &Storage, album_id: i64, handle: &str) -> i64 {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{handle}"),
            title: format!("release {handle}"),
            indexer: None,
            download_client: 1,
            external_id: Some(handle.to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("grab")
        .id
}

// Read from the table itself rather than from the row the pipeline returned.
async fn track_file_grab_links(storage: &Storage) -> Vec<(Option<i64>, i64)> {
    sqlx::query_as("SELECT grab_id, imported_at FROM track_files ORDER BY id")
        .fetch_all(storage.pool().read())
        .await
        .expect("track file grab links")
}

// It knows the file's track, never the release the file came from.
#[tokio::test]
async fn rescan_records_no_grab_link_for_a_file_it_adds() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    write_flac(
        &folder.join("01 - Airbag.flac"),
        &rescan_fixture_tags("Airbag"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        (1, vec![(None, 10)]),
        (summary.added, track_file_grab_links(&storage).await),
        "the file the rescan adds is stored unlinked, stamped at the rescan",
    );
    storage.close().await;
}

fn rescan_fixture_tags(title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(1),
        title: Some(title),
        release_group: Some(ALBUM_RG),
        ..AudioTags::default()
    }
}

// Writes `tags` as a FLAC at `path` and records it on `track_id`, as a file an
// earlier import or a library scan recorded.
async fn record_on_disk(
    storage: &Storage,
    track_id: i64,
    path: &Path,
    length: Option<Duration>,
    tags: &AudioTags<'_>,
) {
    media_files::write_tagged_flac(path, length, tags);
    storage
        .track_files()
        .insert(&track_file(
            track_id,
            path.display().to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("record the file");
}

// Tags naming `album` by `artist` at `track` titled `title`, as a rip tagged
// without a release-group id.
fn library_tags(
    artist: &'static str,
    album: &'static str,
    track: u32,
    title: &'static str,
) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        title: Some(title),
        album: Some(album),
        album_artist: Some(artist),
        ..AudioTags::default()
    }
}

// An album adopted in place can live in a folder without the year suffix: the
// refresh reads the folder its recorded files sit in instead of answering that
// the album's folder is missing.
#[tokio::test]
async fn rescan_reads_the_legacy_folder_of_the_albums_recorded_files() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home"), (1, 2, "Piano Tune")],
    )
    .await;
    let legacy = lib.path().join("Peshay").join("Miles From Home");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &legacy.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    let found = legacy.join("02 - Piano Tune.flac");
    write_flac(
        &found,
        &library_tags("Peshay", "Miles From Home", 2, "Piano Tune"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the legacy folder is on disk, so the refresh reads it");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 1,
            ignored: 0,
            removed: 0,
        },
        summary,
        "the unrecorded file of the legacy folder is added",
    );
    assert_eq!(
        vec![found.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[1]).await,
        "track 2 holds the file found in the legacy folder",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_reads_the_canonical_and_the_legacy_folder_together() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Fort Knox Five",
        "Reminted",
        2008,
        &[
            (1, 1, "Uptown Tricks"),
            (1, 2, "The Brazilian Hipster"),
            (1, 3, "Radio Free DC"),
            (1, 4, "Insurrection"),
        ],
    )
    .await;
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Fort Knox Five",
        "Reminted",
        Some(2008),
        false,
        None,
    );
    let legacy = lib.path().join("Fort Knox Five").join("Reminted");
    let in_canonical = canonical.join("01 - Uptown Tricks.flac");
    write_flac(
        &in_canonical,
        &library_tags("Fort Knox Five", "Reminted", 1, "Uptown Tricks"),
    );
    record_on_disk(
        &storage,
        seeded.track_ids[1],
        &legacy.join("02 - The Brazilian Hipster.flac"),
        None,
        &library_tags("Fort Knox Five", "Reminted", 2, "The Brazilian Hipster"),
    )
    .await;
    let in_legacy = legacy.join("03 - Radio Free DC.flac");
    write_flac(
        &in_legacy,
        &library_tags("Fort Knox Five", "Reminted", 3, "Radio Free DC"),
    );
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[3],
            legacy.join("04 - Insurrection.flac").display().to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("record a file that is gone");

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 1,
            added: 2,
            ignored: 0,
            removed: 0,
        },
        summary,
        "one file of each folder is added and the gone legacy file pruned",
    );
    assert_eq!(
        vec![in_canonical.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[0]).await,
        "track 1 holds the file of the naming-scheme folder",
    );
    assert_eq!(
        vec![in_legacy.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[2]).await,
        "track 3 holds the file of the legacy folder",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[3])
            .await
            .is_empty(),
        "track 4's gone file is pruned",
    );
    storage.close().await;
}

// A recorded file's folder is read only when it lies below a music root folder: a folder outside every root, one reached through `..`, and the root itself (which would walk the whole library) are refused.
#[tokio::test]
async fn rescan_refuses_a_recorded_folder_outside_the_music_roots() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let outside = TempDir::new().expect("a folder outside the library");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[
            (1, 1, "Miles From Home"),
            (1, 2, "Piano Tune"),
            (1, 3, "Truly"),
            (1, 4, "Satisfy My Love"),
        ],
    )
    .await;
    let elsewhere = outside.path().join("Miles From Home");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &elsewhere.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    let dotted = lib
        .path()
        .join("..")
        .join(outside.path().file_name().expect("outside dir name"))
        .join("Dotted");
    record_on_disk(
        &storage,
        seeded.track_ids[1],
        &dotted.join("02 - Piano Tune.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 2, "Piano Tune"),
    )
    .await;
    record_on_disk(
        &storage,
        seeded.track_ids[2],
        &lib.path().join("03 - Truly.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 3, "Truly"),
    )
    .await;
    for folder in [&elsewhere, &dotted, &lib.path().to_path_buf()] {
        write_flac(
            &folder.join("04 - Satisfy My Love.flac"),
            &library_tags("Peshay", "Miles From Home", 4, "Satisfy My Love"),
        );
    }

    let result = cider_import::rescan_album(&storage, seeded.album_id, at(10)).await;

    assert!(
        matches!(result, Err(ImportError::AlbumFolderMissing { .. })),
        "no folder the refresh may read exists: {result:?}",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[3])
            .await
            .is_empty(),
        "no file outside the music roots is recorded",
    );
    storage.close().await;
}

// The refresh answers that the album's folder is missing only when neither the naming-scheme folder nor any folder of its recorded files is on disk — and then prunes nothing, since an unmounted drive looks the same.
#[tokio::test]
async fn rescan_refuses_only_when_no_folder_of_the_album_is_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home")],
    )
    .await;
    let gone = lib
        .path()
        .join("Peshay")
        .join("Miles From Home")
        .join("01 - Miles From Home.flac");
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            gone.display().to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("record a file whose folder is gone");

    let result = cider_import::rescan_album(&storage, seeded.album_id, at(10)).await;

    assert!(
        matches!(result, Err(ImportError::AlbumFolderMissing { .. })),
        "no folder of the album is on disk: {result:?}",
    );
    assert_eq!(
        vec![gone.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[0]).await,
        "nothing is pruned",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_owns_a_mistagged_file_only_in_a_folder_holding_the_albums_files() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Roots Manuva",
        "Badmeaningood, Volume 2",
        2002,
        &[
            (1, 1, "First"),
            (1, 2, "Second"),
            (1, 3, "Third"),
            (1, 4, "Fourth"),
            (1, 5, "Fifth"),
        ],
    )
    .await;
    let legacy = lib
        .path()
        .join("Roots Manuva")
        .join("Badmeaningood, Volume 2 Roots Manuva");
    let tag = "BadMeaninGood vol 2";
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &legacy.join("01 - First.flac"),
        None,
        &library_tags("Roots Manuva", tag, 1, "First"),
    )
    .await;
    let owned = legacy.join("02 - Second.flac");
    write_flac(&owned, &library_tags("Roots Manuva", tag, 2, "Second"));
    write_flac(
        &legacy.join("03 - Something Else.flac"),
        &library_tags("Roots Manuva", tag, 3, "Something Else"),
    );
    write_flac(
        &legacy.join("04 - Fourth.flac"),
        &AudioTags {
            release_group: Some("0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d"),
            ..library_tags("Roots Manuva", tag, 4, "Fourth")
        },
    );
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Roots Manuva",
        "Badmeaningood, Volume 2",
        Some(2002),
        false,
        None,
    );
    write_flac(
        &canonical.join("05 - Fifth.flac"),
        &library_tags("Roots Manuva", tag, 5, "Fifth"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 1,
            ignored: 3,
            removed: 0,
        },
        summary,
        "only the matching file without a release-group tag in the folder of the album's files is added",
    );
    assert_eq!(
        vec![owned.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[1]).await,
        "track 2 holds the mistagged file of the legacy folder",
    );
    storage.close().await;
}

fn untitled_tags(artist: &'static str, album: &'static str, track: u32) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        album: Some(album),
        album_artist: Some(artist),
        ..AudioTags::default()
    }
}

// A file with no title tag in a folder holding the album's files is not the album's on its location alone: its number would be the only evidence.
#[tokio::test]
async fn rescan_owns_no_untitled_file_on_its_location() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Roots Manuva",
        "Badmeaningood, Volume 2",
        2002,
        &[(1, 1, "First"), (1, 2, "Second")],
    )
    .await;
    let legacy = lib
        .path()
        .join("Roots Manuva")
        .join("Badmeaningood, Volume 2 Roots Manuva");
    let tag = "BadMeaninGood vol 2";
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &legacy.join("01 - First.flac"),
        None,
        &library_tags("Roots Manuva", tag, 1, "First"),
    )
    .await;
    write_flac(
        &legacy.join("02.flac"),
        &untitled_tags("Roots Manuva", tag, 2),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the untitled file is ignored",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[1])
            .await
            .is_empty(),
        "track 2 holds no file",
    );
    storage.close().await;
}

// It holds every album of the artist, so neither a loose file there nor another album's folder below it is the album's.
#[tokio::test]
async fn rescan_reads_no_artist_folder_of_a_recorded_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[
            (1, 1, "Miles From Home"),
            (1, 2, "Piano Tune"),
            (1, 3, "Truly"),
        ],
    )
    .await;
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Peshay",
        "Miles From Home",
        Some(1999),
        false,
        None,
    );
    std::fs::create_dir_all(&canonical).expect("naming-scheme folder");
    let artist_folder = lib.path().join("Peshay");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &artist_folder.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    write_flac(
        &artist_folder.join("02 - Piano Tune.flac"),
        &library_tags("Peshay", "Other Album", 2, "Piano Tune"),
    );
    write_flac(
        &artist_folder.join("Other Album").join("03 - Truly.flac"),
        &library_tags("Peshay", "Miles From Home", 3, "Truly"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the naming-scheme folder is on disk");

    assert_eq!(
        cider_import::AlbumRescanSummary::default(),
        summary,
        "nothing in the artist's folder is read",
    );
    for track_id in &seeded.track_ids[1..] {
        assert!(
            track_files::recorded(&storage, *track_id).await.is_empty(),
            "track {track_id} holds no file",
        );
    }
    storage.close().await;
}

#[tokio::test]
async fn rescan_reads_no_artist_folder_of_a_nested_music_root() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home"), (1, 2, "Piano Tune")],
    )
    .await;
    let nested = lib.path().join("Lossless");
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: nested.display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("nested root");
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Peshay",
        "Miles From Home",
        Some(1999),
        false,
        None,
    );
    std::fs::create_dir_all(&canonical).expect("naming-scheme folder");
    let inner_artist_folder = nested.join("Peshay");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &inner_artist_folder.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    write_flac(
        &inner_artist_folder.join("02 - Piano Tune.flac"),
        &library_tags("Peshay", "Other Album", 2, "Piano Tune"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the naming-scheme folder is on disk");

    assert_eq!(
        cider_import::AlbumRescanSummary::default(),
        summary,
        "nothing in the inner root's artist folder is read",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[1])
            .await
            .is_empty(),
        "track 2 holds no file",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_owns_no_file_on_a_folder_shared_with_another_album() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home"), (1, 2, "Piano Tune")],
    )
    .await;
    let other_album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: seeded.artist_id,
            mb_id: None,
            title: "Singles".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("other album");
    let other_track = storage
        .tracks()
        .create(&NewTrack {
            album_id: other_album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Truly".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("other album's track");
    let shared = lib.path().join("Peshay").join("Loose");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &shared.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    record_on_disk(
        &storage,
        other_track.id,
        &shared.join("05 - Truly.flac"),
        None,
        &library_tags("Peshay", "Singles", 1, "Truly"),
    )
    .await;
    write_flac(
        &shared.join("02 - Piano Tune.flac"),
        &library_tags("Peshay", "Singles", 2, "Piano Tune"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the other album's loose file is ignored",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[1])
            .await
            .is_empty(),
        "track 2 holds no file",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_keeps_a_recorded_file_under_no_readable_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home"), (1, 2, "Piano Tune")],
    )
    .await;
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &lib.path()
            .join("Peshay")
            .join("Miles From Home")
            .join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    let unmounted = lib
        .path()
        .join("Peshay")
        .join("Miles From Home CD2")
        .join("02 - Piano Tune.flac");
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[1],
            unmounted.display().to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("record a file whose folder is gone");

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("one folder of the album is on disk");

    assert_eq!(
        cider_import::AlbumRescanSummary::default(),
        summary,
        "nothing is pruned or added",
    );
    assert_eq!(
        vec![unmounted.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[1]).await,
        "the file under no readable folder is kept",
    );
    storage.close().await;
}

#[tokio::test]
async fn rescan_prunes_a_recorded_file_of_a_gone_folder_under_the_naming_scheme_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home")],
    )
    .await;
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Peshay",
        "Miles From Home",
        Some(1999),
        false,
        None,
    );
    std::fs::create_dir_all(&canonical).expect("naming-scheme folder");
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            lib.path()
                .join("Peshay")
                .join("Miles From Home")
                .join("01 - Miles From Home.flac")
                .display()
                .to_string(),
            1,
            Some(QualityTier::Flac),
            None,
            at(1),
        ))
        .await
        .expect("record a file whose folder is gone");

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the naming-scheme folder is on disk");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 1,
            added: 0,
            ignored: 0,
            removed: 0,
        },
        summary,
        "the file of the gone folder is pruned",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[0])
            .await
            .is_empty(),
        "track 1 holds no file",
    );
    storage.close().await;
}

// The refresh still reads it, since cider's naming scheme places it at album depth below the artist's own root.
#[tokio::test]
async fn rescan_reads_the_naming_scheme_folder_below_a_music_root_at_its_artist_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home")],
    )
    .await;
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: lib.path().join("Peshay").display().to_string(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root at the artist folder");
    let canonical = cider_import::album_destination_dir(
        lib.path(),
        "Peshay",
        "Miles From Home",
        Some(1999),
        false,
        None,
    );
    let found = canonical.join("01 - Miles From Home.flac");
    write_flac(
        &found,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the naming-scheme folder is on disk, so the refresh reads it");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 1,
            ignored: 0,
            removed: 0,
        },
        summary,
        "the file of the naming-scheme folder is added",
    );
    assert_eq!(
        vec![found.display().to_string()],
        track_files::recorded(&storage, seeded.track_ids[0]).await,
        "track 1 holds the file of the naming-scheme folder",
    );
    storage.close().await;
}

// A legacy folder holds files under their original names, which need not be UTF-8: such a file is ignored, never recorded under a lossily converted path that names no file on disk.
#[tokio::test]
async fn rescan_ignores_a_non_utf8_path_in_a_legacy_folder() {
    use std::os::unix::ffi::OsStrExt as _;
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Peshay",
        "Miles From Home",
        1999,
        &[(1, 1, "Miles From Home"), (1, 2, "Piano Tune")],
    )
    .await;
    let legacy = lib.path().join("Peshay").join("Miles From Home");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &legacy.join("01 - Miles From Home.flac"),
        None,
        &library_tags("Peshay", "Miles From Home", 1, "Miles From Home"),
    )
    .await;
    write_flac(
        &legacy.join(std::ffi::OsStr::from_bytes(b"02 - Piano Tune \xff.flac")),
        &library_tags("Peshay", "Miles From Home", 2, "Piano Tune"),
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("the legacy folder is on disk");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "the non-UTF-8 file is ignored",
    );
    assert!(
        track_files::recorded(&storage, seeded.track_ids[1])
            .await
            .is_empty(),
        "track 2 holds no file",
    );
    storage.close().await;
}

// A real SoulseekClient reconstructs content_path from
// the configured downloads dir, and the UNCHANGED import pipeline imports the
// fixtured album off it. The download client is built through the real factory
// (`build`) and driven by a wiremock slskd; no pipeline code is special-cased.

// The file names are irrelevant to reconstruction (it keys off the folder name); the on-disk FLAC fixtures are what the import actually walks.
async fn mount_slskd_completed(
    server: &wiremock::MockServer,
    peer: &str,
    remote_dir: &str,
    file_count: usize,
) {
    let files: Vec<serde_json::Value> = (0..file_count)
        .map(|i| {
            serde_json::json!({
                "id": format!("f{i}"),
                "filename": format!("{i:02}.flac"),
                "state": "Completed, Succeeded",
                "size": 10,
                "bytesTransferred": 10
            })
        })
        .collect();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/api/v0/transfers/downloads"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"username": peer, "directories": [{"directory": remote_dir, "files": files}]}
            ])),
        )
        .mount(server)
        .await;
}

fn soulseek_client(
    server_uri: &str,
    downloads_dir: Option<String>,
    path_mappings: PathMappings,
) -> Box<dyn DownloadClient> {
    build_download(
        DownloadClientKind::Soulseek,
        DownloadClientConfig {
            password: Some(SecretString::new("k")),
            path_mappings,
            downloads_dir,
            ..DownloadClientConfig::for_test(
                "slskd",
                url::Url::parse(server_uri).expect("slskd url"),
                DownloadClientAuthKind::ApiKey,
            )
        },
    )
    .expect("soulseek client builds")
}

// Tagged with the release-group id so the strict match path resolves it.
fn fixture_album(parent: &Path, folder: &str, count: u16) -> PathBuf {
    let album_dir = parent.join(folder);
    for n in 1..=count {
        write_flac(
            &album_dir.join(format!("{n:02} Track {n}.flac")),
            &AudioTags {
                track: Some(u32::from(n)),
                title: Some(leak(format!("Track {n}"))),
                release_group: Some(ALBUM_RG),
                ..AudioTags::default()
            },
        );
    }
    album_dir
}

#[tokio::test]
async fn soulseek_reconstructed_album_imports_through_the_real_pipeline() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=3)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "Kid A",
        2000,
        &tracks,
    )
    .await;

    let downloads = TempDir::new().expect("downloads dir");
    let folder = "Kid A (2000) [FLAC]";
    let album_dir = fixture_album(downloads.path(), folder, 3);

    let server = wiremock::MockServer::start().await;
    mount_slskd_completed(&server, "peer", folder, 3).await;
    let client = soulseek_client(
        &server.uri(),
        Some(downloads.path().to_string_lossy().into_owned()),
        PathMappings::default(),
    );

    // The reconstructed content_path resolves to the on-disk album folder.
    let items = client.queue().await.expect("queue");
    assert_eq!(1, items.len(), "one reconstructed album batch");
    assert_eq!(
        album_dir, items[0].content_path,
        "content_path is the on-disk album folder"
    );
    let external_id = items[0].handle.external_id.clone();

    let (events_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .on_download_complete(
            &*client,
            &external_id,
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("import runs off the reconstructed content_path");
    assert_eq!(3, outcomes.len(), "three files imported");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "every file imported: {outcomes:?}",
    );

    for (idx, &track_id) in seeded.track_ids.iter().enumerate() {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "track {} has one file", idx + 1);
        let expected = format!(
            "{root}/Radiohead/Kid A (2000)/{:02} - Track {}.flac",
            idx + 1,
            idx + 1
        );
        assert_eq!(
            expected, files[0].path,
            "Lidarr path from a Soulseek-reconstructed import"
        );
        assert!(Path::new(&files[0].path).exists(), "file landed on disk");
    }

    let events = collect_events(&events_server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "one album event: {events:#?}"
    );
    assert_eq!(0, count_of_type(&events, TYPE_PARTIAL), "no partial event");
    let _ = seeded.artist_id;
    let _ = seeded.album_id;
    storage.close().await;
}

#[tokio::test]
async fn soulseek_reconstruction_crosses_the_path_mapping() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = (1u16..=2)
        .map(|n| (1u16, n, leak(format!("Track {n}"))))
        .collect();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "Amnesiac",
        2001,
        &tracks,
    )
    .await;

    let downloads = TempDir::new().expect("downloads dir");
    let folder = "Amnesiac (2001) [FLAC]";
    let album_dir = fixture_album(downloads.path(), folder, 2);

    let server = wiremock::MockServer::start().await;
    mount_slskd_completed(&server, "peer", folder, 2).await;
    // Config downloads_dir is the CONTAINER path; the mapping resolves it to the
    // real host tempdir the fixtures live under.
    let mappings = PathMappings::from_pairs([(
        "/downloads".to_owned(),
        downloads.path().to_string_lossy().into_owned(),
    )]);
    let client = soulseek_client(&server.uri(), Some("/downloads".to_owned()), mappings);

    let items = client.queue().await.expect("queue");
    assert_eq!(
        album_dir, items[0].content_path,
        "content_path is the host-translated album folder"
    );
    let external_id = items[0].handle.external_id.clone();

    let (events_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .on_download_complete(
            &*client,
            &external_id,
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("import runs off the translated content_path");
    assert_eq!(2, outcomes.len(), "two files imported across the mapping");
    let events = collect_events(&events_server, 1).await;
    assert_eq!(
        1,
        count_of_type(&events, TYPE_IMPORTED),
        "one album event: {events:#?}"
    );
    let _ = seeded;
    storage.close().await;
}

// slskd 0.26.2 answers the album folder with both discs' files flattened into
// one entry of bare names, and each disc folder with its own.
async fn mount_disc_split_enqueue(server: &MockServer) {
    for (directory, files, times) in [
        (
            r"Music\The Beatles",
            serde_json::json!([
                {"filename": "cover.jpg", "size": 5},
                {"filename": "01 Back in the USSR.flac", "size": 10},
                {"filename": "01 Birthday.flac", "size": 10}
            ]),
            0,
        ),
        (
            r"Music\The Beatles\CD1",
            serde_json::json!([{"filename": "01 Back in the USSR.flac", "size": 10}]),
            1,
        ),
        (
            r"Music\The Beatles\CD2",
            serde_json::json!([{"filename": "01 Birthday.flac", "size": 10}]),
            1,
        ),
    ] {
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/api/v0/users/peer/directory"))
            .and(wiremock::matchers::body_json(
                serde_json::json!({"directory": directory}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{"name": directory, "files": files}])),
            )
            .expect(times)
            .mount(server)
            .await;
    }
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/api/v0/transfers/downloads/batches"))
        .and(|request: &Request| {
            serde_json::from_slice::<Value>(&request.body).is_ok_and(|batch| {
                batch["username"].is_string()
                    && batch["options"]["destination"].is_string()
                    && batch["files"].as_array().is_some_and(|files| {
                        files
                            .iter()
                            .all(|file| file["filename"].is_string() && file["size"].is_u64())
                    })
            })
        })
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
            "failures": []
        })))
        .expect(2)
        .mount(server)
        .await;
}

async fn land_enqueued_files(server: &MockServer, downloads: &Path) {
    for request in server.received_requests().await.expect("recorded requests") {
        if request.url.path() != "/api/v0/transfers/downloads/batches" {
            continue;
        }
        let batch: Value = serde_json::from_slice(&request.body).expect("batch json");
        let destination = batch["options"]["destination"]
            .as_str()
            .expect("a destination");
        for file in batch["files"].as_array().expect("the batch's files") {
            let remote = file["filename"].as_str().expect("a remote filename");
            let name = remote.rsplit('\\').next().expect("a file name");
            let title = name
                .trim_start_matches("01 ")
                .trim_end_matches(".flac")
                .to_owned();
            write_flac(
                &downloads.join(destination).join(name),
                &AudioTags {
                    track: Some(1),
                    title: Some(leak(title)),
                    release_group: Some(ALBUM_RG),
                    ..AudioTags::default()
                },
            );
        }
    }
}

async fn mount_disc_split_completed(server: &MockServer) {
    Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/api/v0/transfers/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"username": "peer", "directories": [
                {"directory": r"Music\The Beatles\CD1", "files": [{
                    "id": "t1", "filename": r"Music\The Beatles\CD1\01 Back in the USSR.flac",
                    "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10
                }]},
                {"directory": r"Music\The Beatles\CD2", "files": [{
                    "id": "t2", "filename": r"Music\The Beatles\CD2\01 Birthday.flac",
                    "state": "Completed, Succeeded", "size": 10, "bytesTransferred": 10
                }]}
            ]}
        ])))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_soulseek_album_split_into_disc_folders_imports_each_disc_on_its_disc() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "The Beatles",
        "The Beatles",
        1968,
        &[(1, 1, "Back in the USSR"), (2, 1, "Birthday")],
    )
    .await;
    let downloads = TempDir::new().expect("downloads dir");
    let server = MockServer::start().await;
    mount_disc_split_enqueue(&server).await;
    let client = soulseek_client(
        &server.uri(),
        Some(downloads.path().to_string_lossy().into_owned()),
        PathMappings::default(),
    );

    let handle = client
        .enqueue(EnqueueRequest {
            release_url: ReleaseUrl::PeerFolder {
                peer: "peer".to_owned(),
                remote_dir: r"Music\The Beatles".to_owned(),
            },
            title: "The Beatles - The Beatles".to_owned(),
            save_path: None,
            files: FileSelection::Whole,
            soulseek_match: SoulseekMatch::of_folders(
                2,
                [r"Music\The Beatles\CD1", r"Music\The Beatles\CD2"]
                    .map(str::to_owned)
                    .into(),
            ),
        })
        .await
        .expect("both discs are queued");
    server.verify().await;

    land_enqueued_files(&server, downloads.path()).await;
    mount_disc_split_completed(&server).await;

    let items = client.queue().await.expect("queue");
    // Only the fields the import reads off the item are compared: its handle,
    // folder and state; its names, sizes, progress and save path are left out.
    assert_eq!(1, items.len(), "both discs read as one batch: {items:?}");
    assert_eq!(
        (
            &handle.external_id,
            &downloads.path().join("The Beatles"),
            &QueueState::Completed
        ),
        (
            &items[0].handle.external_id,
            &items[0].content_path,
            &items[0].state
        ),
        "the one batch is the album folder's, completed",
    );

    let (_events_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .on_download_complete(
            &*client,
            &handle.external_id,
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("import runs off the album folder");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "both discs imported: {outcomes:?}",
    );
    let disc_two = storage
        .track_files()
        .by_track(seeded.track_ids[1])
        .await
        .expect("disc 2 files");
    assert_eq!(1, disc_two.len(), "disc 2's track holds its file");
    assert!(
        disc_two[0].path.ends_with("/02-01 - Birthday.flac"),
        "disc 2's track lands on disc 2: {}",
        disc_two[0].path,
    );
    storage.close().await;
}

#[tokio::test]
async fn soulseek_missing_content_path_fails_typed_not_silent() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = vec![(1u16, 1u16, "Track 1")];
    let _seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "The Bends",
        1995,
        &tracks,
    )
    .await;

    let downloads = TempDir::new().expect("downloads dir");
    // Nothing is fixtured under the reported folder, so the reconstructed
    // content_path points at a directory that does not exist.
    let server = wiremock::MockServer::start().await;
    mount_slskd_completed(&server, "peer", "Never Downloaded", 1).await;
    let client = soulseek_client(
        &server.uri(),
        Some(downloads.path().to_string_lossy().into_owned()),
        PathMappings::default(),
    );

    let items = client.queue().await.expect("queue");
    let external_id = items[0].handle.external_id.clone();
    let missing = downloads.path().join("Never Downloaded");
    assert_eq!(missing, items[0].content_path);
    assert!(
        !missing.exists(),
        "the reconstructed folder was never created"
    );

    let (_events_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let err = pipeline
        .on_download_complete(
            &*client,
            &external_id,
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect_err("a missing content_path must surface a typed error");
    assert!(
        matches!(err, ImportError::File(_)),
        "a non-existent content_path fails typed (not a silent skip): {err:?}",
    );
    storage.close().await;
}

async fn load_album(storage: &Storage, id: i64) -> Album {
    storage
        .albums()
        .by_id(id)
        .await
        .expect("load album")
        .expect("album present")
}

async fn seed_two_track_album_with_track_one_on_disk(
    storage: &Storage,
) -> (TempDir, SeededAlbum, PathBuf) {
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = vec![(1, 1, "Track 1"), (1, 2, "Track 2")];
    let seeded = seed_album(
        storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;

    // A layout cider never would have created (no `Artist/Album (Year)/NN - …`).
    let on_disk = lib.path().join("dump").join("track one.flac");
    write_flac(
        &on_disk,
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("OK Computer"),
            album_artist: Some("Radiohead"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    (lib, seeded, on_disk)
}

#[tokio::test]
async fn adopt_album_in_place_records_track_file_at_its_own_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(
        vec![on_disk.display().to_string()],
        files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "one track_files row for track 1, recorded at the file's own path, unmoved",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_records_no_grab_link() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        vec![(None, 5_000)],
        track_file_grab_links(&storage).await,
        "a scan-adopted track file came from no grab, so its row stays unlinked",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_writes_imported_history() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    let history = storage
        .track_history()
        .by_track(seeded.track_ids[0])
        .await
        .expect("hist");
    assert!(
        history
            .iter()
            .any(|row| row.kind == TrackHistoryKind::Imported),
        "an Imported track-history row was written for the adoption: {history:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_does_not_mutate_the_filesystem() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;
    let before = scan_fixture::fingerprint_tree(&[lib.path()]);

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        before,
        scan_fixture::fingerprint_tree(&[lib.path()]),
        "adoption moved / renamed / copied / hardlinked / touched nothing",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_is_idempotent_on_the_leaf_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("first adopt");
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(6_000))
        .await
        .expect("second adopt");

    assert_eq!(
        1,
        storage
            .track_files()
            .by_track(seeded.track_ids[0])
            .await
            .expect("files")
            .len(),
        "the second adoption of the same path created no second row",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopted_track_file_records_its_format_quality() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(
        Some(QualityTier::Flac),
        files[0].quality,
        "an adopted FLAC records the Flac tier",
    );
    storage.close().await;
}

// Unlike `rescan_album`, an adopt never prunes rows.
#[tokio::test]
async fn adopt_album_in_place_does_not_prune_absent_rows() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;

    // Track 2 already has a row pointing at a path that does not exist on disk —
    // exactly the row `rescan_album` would prune. Adoption must NOT touch it.
    let absent = "/absent/does-not-exist/track two.flac".to_owned();
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[1],
            absent.clone(),
            0,
            None,
            None,
            at(1),
        ))
        .await
        .expect("seed absent-path row");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    let surviving = storage
        .track_files()
        .by_track(seeded.track_ids[1])
        .await
        .expect("files");
    assert_eq!(
        vec![absent],
        surviving.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "the absent-path row for track 2 was left untouched — no prune",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_monitors_the_album_it_completes() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let track_two = lib.path().join("dump").join("track two.flac");
    write_flac(&track_two, &ok_computer_tags(2, "Track 2"));
    // The pre-adopt state the scan creates: child album seeded unmonitored.
    storage
        .albums()
        .update(
            seeded.album_id,
            &AlbumUpdate {
                monitored: Some(false),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("unmonitor");
    let other = storage
        .albums()
        .create(&NewAlbum {
            artist_id: seeded.artist_id,
            mb_id: None,
            title: "Kid A".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("another album of the artist");
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    pipeline
        .adopt_album_in_place(&album, &[on_disk, track_two], at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        (true, false),
        (
            load_album(&storage, seeded.album_id).await.monitored,
            load_album(&storage, other.id).await.monitored,
        ),
        "the adopt monitored the album whose every track it filled; the artist's other album \
         kept its flag",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_leaves_an_album_it_leaves_incomplete_unmonitored() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;

    let outcomes = adopt_files(&storage, seeded.album_id, &[on_disk]).await;

    assert_eq!(
        (vec![Some(seeded.track_ids[0])], false),
        (
            landed_tracks(&outcomes),
            load_album(&storage, seeded.album_id).await.monitored,
        ),
        "track 1 lands, and track 2, still without a file, keeps the album unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_monitors_an_album_missing_only_an_optional_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    storage
        .tracks()
        .mark_edition_extras(seeded.album_id, &seeded.track_ids[1..], at(4_000))
        .await
        .expect("mark track 2 optional");

    adopt_files(&storage, seeded.album_id, &[on_disk]).await;

    assert!(
        load_album(&storage, seeded.album_id).await.monitored,
        "an optional track without a file never withholds the album's monitoring",
    );
    storage.close().await;
}

async fn unmonitor_album(storage: &Storage, album_id: i64) {
    storage
        .albums()
        .update(
            album_id,
            &AlbumUpdate {
                monitored: Some(false),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("unmonitor");
}

fn ok_computer_tags(track: u32, title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        title: Some(title),
        album: Some("OK Computer"),
        album_artist: Some("Radiohead"),
        release_group: Some(ALBUM_RG),
        ..AudioTags::default()
    }
}

#[tokio::test]
async fn adopt_album_in_place_leaves_the_album_unmonitored_while_a_file_of_the_unit_matches_no_track()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    let stranger = lib.path().join("dump").join("stranger.flac");
    write_flac(&stranger, &ok_computer_tags(2, "Unrelated Song"));

    let outcomes = adopt_files(&storage, seeded.album_id, &[on_disk, stranger]).await;

    // Uncompared: the Imported `album_id` and `landed` payload and the
    // NoTrackMatch `source`; the outcome kinds in file order are what is pinned.
    assert!(
        matches!(
            outcomes.as_slice(),
            [
                MusicImportOutcome::Imported { .. },
                MusicImportOutcome::NoTrackMatch { .. }
            ]
        ),
        "track 1 lands and the stranger matches no track: {outcomes:?}",
    );
    assert!(
        !load_album(&storage, seeded.album_id).await.monitored,
        "a file of the unit left unrecorded withholds the album's monitoring",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_reports_a_file_recorded_on_another_album_and_leaves_the_album_unmonitored()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    let other = storage
        .albums()
        .create(&NewAlbum {
            artist_id: seeded.artist_id,
            mb_id: None,
            title: "Kid A".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("another album of the artist");
    let other_track = storage
        .tracks()
        .create(&NewTrack {
            album_id: other.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Everything in Its Right Place".to_owned(),
            duration_ms: Some(200_000),
        })
        .await
        .expect("the other album's track");
    let elsewhere = lib.path().join("dump").join("elsewhere.flac");
    write_flac(&elsewhere, &ok_computer_tags(2, "Track 2"));
    let elsewhere_path = elsewhere.to_str().expect("utf8 path").to_owned();
    storage
        .track_files()
        .insert(&track_file(
            other_track.id,
            elsewhere_path.clone(),
            1,
            None,
            None,
            at(4_000),
        ))
        .await
        .expect("the other album records the file");

    let outcomes = adopt_files(&storage, seeded.album_id, &[on_disk, elsewhere]).await;

    // Uncompared: the Imported `album_id` and `landed` payload; the second
    // outcome is compared whole below.
    assert!(
        matches!(outcomes.first(), Some(MusicImportOutcome::Imported { .. })),
        "track 1 lands: {outcomes:?}",
    );
    assert_eq!(
        (
            Some(&MusicImportOutcome::RecordedOnAnotherAlbum {
                album_id: seeded.album_id,
                source: elsewhere_path.clone(),
            }),
            vec![elsewhere_path],
            false,
        ),
        (
            outcomes.get(1),
            storage
                .track_files()
                .by_track(other_track.id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            load_album(&storage, seeded.album_id).await.monitored,
        ),
        "the file another album records is reported, keeps its record, and withholds the \
         album's monitoring",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopt_failing_part_way_records_nothing_and_its_retry_monitors_the_album() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    let second = lib.path().join("dump").join("track two.flac");
    write_flac(&second, &ok_computer_tags(2, "Track 2"));
    let files = [on_disk, second];
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER failing_adoption BEFORE INSERT ON track_files \
         WHEN NEW.track_id = {second} BEGIN SELECT RAISE(ABORT, 'injected fault'); END",
        second = seeded.track_ids[1],
    )))
    .execute(storage.pool().write())
    .await
    .expect("arm the recording fault");
    let album = load_album(&storage, seeded.album_id).await;
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    pipeline
        .adopt_album_in_place(&album, &files, at(5_000))
        .await
        .expect_err("the second file's record fails the adopt");
    assert_eq!(
        (true, false),
        (
            storage
                .track_files()
                .by_track(seeded.track_ids[0])
                .await
                .expect("files")
                .is_empty(),
            load_album(&storage, seeded.album_id).await.monitored,
        ),
        "the failed adopt records none of the unit's files and leaves the album unmonitored",
    );

    sqlx::query("DROP TRIGGER failing_adoption")
        .execute(storage.pool().write())
        .await
        .expect("disarm the recording fault");
    let outcomes = pipeline
        .adopt_album_in_place(&album, &files, at(6_000))
        .await
        .expect("the retry adopts");
    assert_eq!(
        (
            vec![Some(seeded.track_ids[0]), Some(seeded.track_ids[1])],
            true
        ),
        (
            landed_tracks(&outcomes),
            load_album(&storage, seeded.album_id).await.monitored
        ),
        "the retry records both files and monitors the album",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopt_of_no_file_leaves_the_album_unmonitored() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_lib, seeded, _on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;

    let outcomes = adopt_files(&storage, seeded.album_id, &[]).await;

    assert_eq!(
        (Vec::<MusicImportOutcome>::new(), false),
        (
            outcomes,
            load_album(&storage, seeded.album_id).await.monitored
        ),
        "an adopt of no file reports nothing and leaves the album unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_never_monitors_an_album_holding_a_file_outside_the_unit() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[1],
            lib.path()
                .join("lidarr")
                .join("02 - Track 2.flac")
                .to_string_lossy()
                .into_owned(),
            1,
            None,
            None,
            at(4_000),
        ))
        .await
        .expect("track 2 holds a file of another folder");

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&on_disk)).await;

    assert_eq!(
        (vec![Some(seeded.track_ids[0])], false),
        (
            landed_tracks(&outcomes),
            load_album(&storage, seeded.album_id).await.monitored
        ),
        "the unit's file lands, and the album that already held a file stays unmonitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_rescan_bringing_a_new_file_to_an_adopted_folder_keeps_the_album_unmonitored() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    storage
        .tracks()
        .mark_edition_extras(seeded.album_id, &seeded.track_ids[1..], at(4_000))
        .await
        .expect("mark track 2 optional");
    let first = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&on_disk)).await;
    assert_eq!(
        (vec![Some(seeded.track_ids[0])], true),
        (
            landed_tracks(&first),
            load_album(&storage, seeded.album_id).await.monitored
        ),
        "the first adopt records the whole folder and, track 2 being optional, monitors the album",
    );
    unmonitor_album(&storage, seeded.album_id).await;
    let second = lib.path().join("dump").join("track two.flac");
    write_flac(&second, &ok_computer_tags(2, "Track 2"));

    let outcomes = adopt_files(&storage, seeded.album_id, &[on_disk, second]).await;

    assert_eq!(
        (vec![Some(seeded.track_ids[1])], false),
        (
            landed_tracks(&outcomes),
            load_album(&storage, seeded.album_id).await.monitored
        ),
        "the rescan records the new file and keeps the operator's unmonitor",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_leaves_the_album_unmonitored_while_a_file_duplicates_a_held_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, on_disk) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    unmonitor_album(&storage, seeded.album_id).await;
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            on_disk.to_str().expect("utf8 path").to_owned(),
            1,
            None,
            None,
            at(4_000),
        ))
        .await
        .expect("track 1 holds the unit's own file");
    let copy = lib.path().join("dump").join("track one copy.flac");
    write_flac(&copy, &ok_computer_tags(1, "Track 1"));
    let second = lib.path().join("dump").join("track two.flac");
    write_flac(&second, &ok_computer_tags(2, "Track 2"));

    let outcomes = adopt_files(&storage, seeded.album_id, &[on_disk, copy, second]).await;

    // Uncompared: the ContestedSlot `album_id` and `source` and the Imported
    // `album_id` and `landed` payload; the kinds and `held` are what is pinned.
    assert!(
        matches!(
            outcomes.as_slice(),
            [
                MusicImportOutcome::ContestedSlot { held: true, .. },
                MusicImportOutcome::Imported { .. }
            ]
        ),
        "the copy meets its held track and track 2 lands: {outcomes:?}",
    );
    assert!(
        !load_album(&storage, seeded.album_id).await.monitored,
        "a copy of a held track withholds the album's monitoring",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_reports_an_unrelated_file_as_tagged_for_another_album() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = vec![(1, 1, "Track 1"), (1, 2, "Track 2")];
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;
    let album = load_album(&storage, seeded.album_id).await;

    // Tags for a different album entirely — the identity gate fails, no track resolves.
    let on_disk = lib.path().join("dump").join("stranger.flac");
    write_flac(
        &on_disk,
        &AudioTags {
            track: Some(1),
            title: Some("Unrelated Song"),
            album: Some("Some Other Record"),
            album_artist: Some("Another Band"),
            ..AudioTags::default()
        },
    );

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    assert!(
        matches!(
            outcomes.as_slice(),
            [MusicImportOutcome::TaggedForAnotherAlbum { .. }]
        ),
        "an unrelated file is one TaggedForAnotherAlbum outcome: {outcomes:?}",
    );
    assert!(
        storage
            .track_files()
            .by_track(seeded.track_ids[0])
            .await
            .expect("files")
            .is_empty(),
        "no track_files row was written for the album",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_file_tagged_for_another_release_group_lands_by_its_title() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Chinese Man",
        "The Groove Sessions Volume 5",
        2023,
        &[(1, 1, "Track 1")],
    )
    .await;
    let file = lib.path().join("dump").join("01 Track 1.flac");
    write_flac(
        &file,
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("The Groove Sessions, Vol. 5"),
            album_artist: Some("Chinese Man"),
            release_group: Some("5215ac84-1f9c-4a3e-9d1b-2c6f0e8a7b19"),
            ..AudioTags::default()
        },
    );

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&file)).await;

    assert_eq!(
        vec![Some(seeded.track_ids[0])],
        landed_tracks(&outcomes),
        "a file whose release group and album title name another album lands on the track its \
         title names: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_held_track_duplicate_names_its_track_and_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        AIRBAG_AND_PARANOID,
    )
    .await;
    let held = lib.path().join("held").join("01 Airbag.flac");
    record_on_disk(
        &storage,
        seeded.track_ids[0],
        &held,
        None,
        &rescan_fixture_tags("Airbag"),
    )
    .await;
    let copy = lib.path().join("dump").join("01 Airbag.flac");
    media_files::write_tagged_flac(
        &copy,
        Some(Duration::from_millis(311_500)),
        &rescan_fixture_tags("Airbag"),
    );

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&copy)).await;

    assert_eq!(
        vec![MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[0],
            source: copy.display().to_string(),
            duration_ms: Some(311_500),
            held: true,
        }],
        outcomes,
        "the duplicate names the held track and its own length",
    );
    storage.close().await;
}

async fn adopt_files(
    storage: &Storage,
    album_id: i64,
    files: &[PathBuf],
) -> Vec<MusicImportOutcome> {
    let album = load_album(storage, album_id).await;
    let (bus, _disp) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(&album, files, at(5_000))
        .await
        .expect("adopt in place")
}

// A file whose tags name no album of its own — no album tag, or the `[standalone recordings]` / `[unknown]` placeholder, and no release-group tag — is adopted onto the track its title and tagged number name.
#[tokio::test]
async fn adopt_album_in_place_adopts_files_naming_no_album_by_title_and_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(
        &storage,
        "Trentemøller",
        "The Last Resort",
        &[
            (1, 1, "Take Me Into Your Skin"),
            (1, 2, "Evil Dub"),
            (1, 3, "Miss You"),
        ],
    )
    .await;
    let files: Vec<PathBuf> = [
        (1, "Take Me Into Your Skin", None),
        (2, "Evil Dub", Some("[standalone recordings]")),
        (3, "Miss You", Some("[unknown]")),
    ]
    .into_iter()
    .map(|(track, title, album)| {
        let file = lib
            .path()
            .join("The Last Resort")
            .join(format!("{track:02} {title}.flac"));
        write_flac(
            &file,
            &AudioTags {
                track: Some(track),
                title: Some(title),
                album,
                album_artist: Some("Trentemøller"),
                ..AudioTags::default()
            },
        );
        file
    })
    .collect();

    let outcomes = adopt_files(&storage, seeded.album_id, &files).await;

    assert_eq!(
        seeded
            .track_ids
            .iter()
            .copied()
            .map(Some)
            .collect::<Vec<_>>(),
        landed_tracks(&outcomes),
        "every file lands on the track its title and number name: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_adopts_a_file_naming_another_album_whose_title_and_number_match() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(
        &storage,
        "Radiohead",
        "OK Computer",
        &[(1, 1, "Track 1"), (1, 2, "Track 2")],
    )
    .await;
    let file = lib.path().join("OK Computer").join("02 Track 2.flac");
    write_flac(
        &file,
        &AudioTags {
            track: Some(2),
            title: Some("Track 2"),
            album: Some("Kid A"),
            album_artist: Some("Radiohead"),
            ..AudioTags::default()
        },
    );

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&file)).await;

    assert_eq!(
        vec![Some(seeded.track_ids[1])],
        landed_tracks(&outcomes),
        "a file tagged for Kid A lands on the OK Computer track its title and number name: \
         {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_names_untitled_files_by_the_titles_their_names_give() {
    const NINETEEN_NINETY_FIVE: [(&str, u64, &str); 15] = [
        ("Johnson", 338_706, "0e9249bd-3936-4152-9adc-8a9e5dcd41b6"),
        (
            "Love Hope Change",
            281_733,
            "9130a000-3784-4c20-8b25-39ee529d7fef",
        ),
        (
            "Swallowed the Moon",
            205_026,
            "e6017099-bdfe-45ab-ad77-91a829b596fe",
        ),
        ("Spring", 236_480, "bce8d628-86b2-4624-93e5-66c025bddece"),
        ("Dope", 161_880, "0a593887-75be-465d-9f8d-4da93be56ea5"),
        ("King Size", 297_426, "54ab4fd1-6898-445a-8dea-c83739e40edb"),
        ("Holmes", 94_480, "9456a3fb-99fe-4e34-bfe3-25d7f9efe8d1"),
        (
            "Don Gil Dub",
            213_440,
            "a3a7cbe6-82fe-43ff-84df-af6c4ef185f5",
        ),
        (
            "Stop Screaming",
            315_946,
            "fd83f4f1-4c8b-4db8-89ac-dbd5e1e17f62",
        ),
        ("Morning", 315_226, "15b6d397-ba74-4f88-b4fe-6a93d27116ab"),
        (
            "White Widow",
            325_200,
            "d8951403-0a89-4f01-92b2-d21ddb715a2c",
        ),
        (
            "In Bed With K+D",
            257_906,
            "64a649ad-2690-470f-ab29-49e4463294d3",
        ),
        ("Ambiente", 343_586, "5b4f6888-4334-462e-9016-434dda9e9933"),
        ("One Break", 794_520, "13c3511b-e310-470a-a3d0-f183fad055fd"),
        ("Love Talk", 158_333, "c3d73bac-7847-4ae6-93a4-95adc9b2f522"),
    ];
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(&storage, "Kruder & Dorfmeister", "1995", &[]).await;
    let mut track_ids = Vec::with_capacity(NINETEEN_NINETY_FIVE.len());
    for (number, (title, length, recording)) in (1..).zip(NINETEEN_NINETY_FIVE) {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: seeded.album_id,
                mb_id: Some(cider_core::MbId::try_from(recording).expect("recording mbid")),
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(i64::try_from(length).expect("the length fits")),
            })
            .await
            .expect("track");
        track_ids.push(Some(track.id));
    }
    let folder = lib.path().join("Kruder & Dorfmeister").join("1995 (2020)");
    let files: Vec<PathBuf> = (1_u32..)
        .zip(NINETEEN_NINETY_FIVE)
        .map(|(number, (title, length, recording))| {
            let file = folder.join(format!(
                "Kruder & Dorfmeister - 1995 - {number:02} - {title}.flac"
            ));
            media_files::write_tagged_flac(
                &file,
                Some(Duration::from_millis(length)),
                &AudioTags {
                    recording: Some(recording),
                    ..AudioTags::default()
                },
            );
            file
        })
        .collect();

    let outcomes = adopt_files(&storage, seeded.album_id, &files).await;

    assert_eq!(
        track_ids,
        landed_tracks(&outcomes),
        "every file lands on the track its name's number and title name: {outcomes:?}",
    );
    assert!(
        files.iter().all(|file| file.is_file()),
        "every file stays where it lies",
    );
    storage.close().await;
}

const AIRBAG_RECORDING: &str = "0b4ae9f9-01ca-4aa6-9a1c-3c6c0a1a6e2b";

// The untitled copy and the held file have one length: only the claim's strength decides.
async fn adopt_an_untitled_copy_of_a_held_track(
    recording: Option<&'static str>,
) -> (Vec<MusicImportOutcome>, TempDir, PathBuf, PathBuf) {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(&storage, "Radiohead", "OK Computer", &[]).await;
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: seeded.album_id,
            mb_id: Some(cider_core::MbId::try_from(AIRBAG_RECORDING).expect("recording mbid")),
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            duration_ms: Some(284_000),
        })
        .await
        .expect("track");
    let held = lib.path().join("held").join("01 Airbag.flac");
    let length = Some(Duration::from_secs(284));
    record_on_disk(
        &storage,
        track.id,
        &held,
        length,
        &rescan_fixture_tags("Airbag"),
    )
    .await;
    let copy = lib.path().join("dump").join("01 - Airbag.flac");
    media_files::write_tagged_flac(
        &copy,
        length,
        &AudioTags {
            recording,
            ..AudioTags::default()
        },
    );
    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&copy)).await;
    storage.close().await;
    (outcomes, lib, held, copy)
}

#[tokio::test]
async fn an_untitled_copy_named_by_its_file_name_yields_to_a_held_file() {
    let (outcomes, _lib, held, copy) = adopt_an_untitled_copy_of_a_held_track(None).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [MusicImportOutcome::ContestedSlot { held: true, .. }]
        ),
        "a claim read from the file name is loose, so it yields to the held file: {outcomes:?}",
    );
    assert!(held.is_file() && copy.is_file(), "both files stay on disk");
}

#[tokio::test]
async fn an_untitled_copy_carrying_the_tracks_recording_is_removed_as_a_copy() {
    let (outcomes, _lib, held, copy) =
        adopt_an_untitled_copy_of_a_held_track(Some(AIRBAG_RECORDING)).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [MusicImportOutcome::RemovedAsCopy { .. }]
        ),
        "the track's recording id makes the claim strict, so the copy is removed: {outcomes:?}",
    );
    assert!(
        held.is_file() && !copy.exists(),
        "the held file stays and the copy is gone",
    );
}

const CAMPFIRE_PHILOSOPHY: [TrackSpec; 3] = [
    (1, 1, "Into the Woods"),
    (1, 2, "Campfire Philosophy"),
    (1, 3, "Morning Dew"),
];

fn tagged_campfire_philosophy_lp(lib: &TempDir, track: u32, title: &'static str) -> PathBuf {
    let file = lib
        .path()
        .join("Campfire Philosophy (2016)")
        .join(format!("{track:02} {title}.flac"));
    write_flac(
        &file,
        &AudioTags {
            track: Some(track),
            title: Some(title),
            album: Some("Campfire Philosophy LP"),
            album_artist: Some("Actraiser"),
            ..AudioTags::default()
        },
    );
    file
}

#[tokio::test]
async fn adopt_album_in_place_places_every_file_whose_title_lands_whatever_its_album_tag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(
        &storage,
        "Actraiser",
        "Campfire Philosophy",
        &CAMPFIRE_PHILOSOPHY,
    )
    .await;
    let files: Vec<PathBuf> = CAMPFIRE_PHILOSOPHY
        .iter()
        .map(|&(_disc, track, title)| tagged_campfire_philosophy_lp(&lib, u32::from(track), title))
        .collect();

    let outcomes = adopt_files(&storage, seeded.album_id, &files).await;

    assert_eq!(
        seeded
            .track_ids
            .iter()
            .copied()
            .map(Some)
            .collect::<Vec<_>>(),
        landed_tracks(&outcomes),
        "every file tagged \"Campfire Philosophy LP\" lands on the track its title names: \
         {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_still_refuses_a_file_tagged_for_another_album_whose_title_lands_nowhere()
 {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(
        &storage,
        "Actraiser",
        "Campfire Philosophy",
        &CAMPFIRE_PHILOSOPHY,
    )
    .await;
    let file = tagged_campfire_philosophy_lp(&lib, 2, "Lonely Traveller");

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&file)).await;

    assert_eq!(
        vec![MusicImportOutcome::TaggedForAnotherAlbum {
            album_id: seeded.album_id,
            source: file.display().to_string(),
        }],
        outcomes,
        "a file whose title is no track of the album is still tagged for another album",
    );
    storage.close().await;
}

// A release-group id no album of the library carries, tagged on a file whose other tags name the adopted album.
const ANOTHER_RG: &str = "c0ffee00-1111-4222-8333-444455556666";

async fn adopt_ok_computer_file(
    name: &str,
    tags: &AudioTags<'_>,
) -> (SeededAlbum, PathBuf, Vec<MusicImportOutcome>) {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) =
        seed_in_library(&storage, "Radiohead", "OK Computer", &[(1, 1, "Track 1")]).await;
    let file = lib.path().join("OK Computer").join(name);
    write_flac(&file, tags);
    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&file)).await;
    storage.close().await;
    (seeded, file, outcomes)
}

#[tokio::test]
async fn adopt_album_in_place_adopts_a_file_whose_album_tag_names_the_album_without_an_artist_tag()
{
    let (seeded, _file, outcomes) = adopt_ok_computer_file(
        "01 Track 1.flac",
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("OK Computer"),
            ..AudioTags::default()
        },
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[0])],
        landed_tracks(&outcomes),
        "the album tag alone names the album: {outcomes:?}",
    );
}

#[tokio::test]
async fn adopt_album_in_place_adopts_a_file_whose_release_group_tag_names_another_group_when_its_album_and_artist_do()
 {
    let (seeded, _file, outcomes) = adopt_ok_computer_file(
        "01 Track 1.flac",
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("OK Computer"),
            album_artist: Some("Radiohead"),
            release_group: Some(ANOTHER_RG),
            ..AudioTags::default()
        },
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[0])],
        landed_tracks(&outcomes),
        "the album and artist tags outweigh the other group's id: {outcomes:?}",
    );
}

#[tokio::test]
async fn adopt_album_in_place_adopts_a_file_naming_another_release_group_without_an_artist_tag() {
    let (seeded, _file, outcomes) = adopt_ok_computer_file(
        "01 Track 1.flac",
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("OK Computer"),
            release_group: Some(ANOTHER_RG),
            ..AudioTags::default()
        },
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[0])],
        landed_tracks(&outcomes),
        "the title landing on a track outweighs another group's id: {outcomes:?}",
    );
}

#[tokio::test]
async fn a_rescan_still_refuses_an_unvouched_file_without_an_artist_tag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root_path = lib.path().to_str().expect("utf8 lib path");
    let seeded = seed_album(
        &storage,
        root_path,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Track 1")],
    )
    .await;
    let folder = cider_import::album_destination_dir(
        Path::new(root_path),
        "Radiohead",
        "OK Computer",
        Some(1997),
        false,
        None,
    );
    write_flac(
        &folder.join("01 - Track 1.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Track 1"),
            album: Some("OK Computer"),
            ..AudioTags::default()
        },
    );

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        AlbumRescanSummary {
            pruned: 0,
            added: 0,
            ignored: 1,
            removed: 0,
        },
        summary,
        "a rescan needs the artist tag beside the album tag",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_refuses_a_file_naming_no_album_whose_tagged_number_disagrees() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_in_library(
        &storage,
        "Radiohead",
        "OK Computer",
        &[(1, 1, "Track 1"), (1, 2, "Track 2")],
    )
    .await;
    let file = lib.path().join("OK Computer").join("01 Track 2.flac");
    write_flac(
        &file,
        &AudioTags {
            track: Some(1),
            title: Some("Track 2"),
            album: Some("[standalone recordings]"),
            album_artist: Some("Radiohead"),
            ..AudioTags::default()
        },
    );

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&file)).await;

    assert_eq!(
        vec![MusicImportOutcome::NoTrackMatch {
            source: file.display().to_string(),
        }],
        outcomes,
        "the file is tagged track 1, so its title never moves it to track 2",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_skips_a_non_utf8_path() {
    use std::os::unix::ffi::OsStrExt as _;
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = vec![(1, 1, "Track 1"), (1, 2, "Track 2")];
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;
    let album = load_album(&storage, seeded.album_id).await;

    let dir = lib.path().join("dump");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let on_disk = dir.join(std::ffi::OsStr::from_bytes(b"track one \xff.flac"));
    std::fs::write(&on_disk, b"rejected before the tag read").expect("write");

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&on_disk), at(5_000))
        .await
        .expect("adopt in place");

    assert!(
        matches!(
            outcomes.as_slice(),
            [MusicImportOutcome::SkippedNonUtf8Path { .. }]
        ),
        "the non-UTF-8 track is one soft skip outcome: {outcomes:?}",
    );
    assert!(
        storage
            .track_files()
            .by_track(seeded.track_ids[0])
            .await
            .expect("files")
            .is_empty(),
        "no track_files row was written for the rejected path",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_adopts_only_the_exact_file_when_a_decorated_one_claims_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, exact) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;
    let decorated = lib.path().join("dump").join("track one (120321_01).flac");
    write_flac(&decorated, &adopt_fixture_tags("Track 1 (120321_01)"));

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_album_in_place(&album, &[decorated.clone(), exact.clone()], at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[0],
            source: decorated.display().to_string(),
            duration_ms: None,
            held: false,
        },
        outcomes[0],
        "the decorated file yields the track its exact sibling claims",
    );
    assert!(
        matches!(outcomes[1], MusicImportOutcome::Imported { .. }),
        "the exact file is adopted: {outcomes:?}",
    );
    // Paths only: `id`, `size_bytes`, `quality`, `parsed` and `imported_at` are omitted.
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        vec![exact.display().to_string()],
        paths,
        "track 1 holds only the exact file",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_refuses_a_decorated_file_for_a_track_holding_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, exact) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let album = load_album(&storage, seeded.album_id).await;
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            exact.display().to_string(),
            1,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the exact file");
    let decorated = lib.path().join("dump").join("track one (120321_01).flac");
    write_flac(&decorated, &adopt_fixture_tags("Track 1 (120321_01)"));

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&decorated), at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        vec![MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[0],
            source: decorated.display().to_string(),
            duration_ms: None,
            held: true,
        }],
        outcomes,
        "the decorated file is not adopted onto a track holding a file",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[0])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "track 1 still holds one file: {files:?}");
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_refuses_an_as_written_file_for_a_track_holding_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, exact) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[0],
            exact.display().to_string(),
            1,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the exact file");
    let copy = lib.path().join("copy").join("track one.flac");
    write_flac(&copy, &adopt_fixture_tags("Track 1"));

    let outcomes = adopt_files(&storage, seeded.album_id, std::slice::from_ref(&copy)).await;

    assert_eq!(
        (
            vec![MusicImportOutcome::ContestedSlot {
                album_id: seeded.album_id,
                track_id: seeded.track_ids[0],
                source: copy.display().to_string(),
                duration_ms: None,
                held: true,
            }],
            vec![exact.display().to_string()],
        ),
        (
            outcomes,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "the second copy is not adopted and track 1 keeps its one file",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_records_neither_of_two_as_written_files_for_one_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (lib, seeded, exact) = seed_two_track_album_with_track_one_on_disk(&storage).await;
    let twin = lib.path().join("dump").join("Track 1.flac");
    write_flac(&twin, &adopt_fixture_tags("Track 1"));

    let outcomes = adopt_files(&storage, seeded.album_id, &[exact.clone(), twin.clone()]).await;

    assert_eq!(
        (
            vec![
                MusicImportOutcome::ContestedSlot {
                    album_id: seeded.album_id,
                    track_id: seeded.track_ids[0],
                    source: exact.display().to_string(),
                    duration_ms: None,
                    held: false,
                },
                MusicImportOutcome::ContestedSlot {
                    album_id: seeded.album_id,
                    track_id: seeded.track_ids[0],
                    source: twin.display().to_string(),
                    duration_ms: None,
                    held: false,
                },
            ],
            Vec::<String>::new(),
        ),
        (
            outcomes,
            track_files::recorded(&storage, seeded.track_ids[0]).await,
        ),
        "neither copy of track 1 is recorded",
    );
    storage.close().await;
}

fn adopt_fixture_tags(title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(1),
        title: Some(title),
        album: Some("OK Computer"),
        album_artist: Some("Radiohead"),
        release_group: Some(ALBUM_RG),
        ..AudioTags::default()
    }
}

async fn hold_destination_for_track(storage: &Storage, dest: &str, track_id: i64) {
    let dest_path = Path::new(dest);
    std::fs::create_dir_all(dest_path.parent().expect("destination folder"))
        .expect("mkdir destination folder");
    std::fs::write(dest_path, b"another-track-file").expect("write foreign destination");
    storage
        .track_files()
        .insert(&track_file(
            track_id,
            dest.to_owned(),
            18,
            None,
            None,
            at(1),
        ))
        .await
        .expect("record the foreign destination");
}

// A re-scan of an imported file a post-import enhancer rewrote in place (copy mode: the library file is no longer the download's inode or bytes) is the file already landed.
#[tokio::test]
async fn a_rescan_of_a_file_rewritten_after_import_is_already_landed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;

    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-enhanced", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let track_id = seeded.track_ids[0];

    let first = pipeline
        .on_download_complete(
            &client,
            "hash-enhanced",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("first import");
    assert!(
        matches!(first.as_slice(), [MusicImportOutcome::Imported { .. }]),
        "the file lands on the first tick: {first:?}",
    );
    let dest = storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")[0]
        .path
        .clone();
    std::fs::remove_file(&dest).expect("remove destination");
    std::fs::write(&dest, b"replaygain-rewritten-bytes").expect("rewrite destination");

    let second = pipeline
        .on_download_complete(
            &client,
            "hash-enhanced",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("re-scan");
    assert!(
        matches!(
            second.as_slice(),
            [MusicImportOutcome::SkippedIdentical { .. }]
        ),
        "the rewritten file is the one already landed: {second:?}",
    );
    assert_eq!(
        0,
        conflict_history_rows(&storage, track_id).await,
        "no conflict row",
    );
    assert_eq!(
        b"replaygain-rewritten-bytes".as_slice(),
        std::fs::read(&dest).expect("read destination"),
        "the library file is left alone",
    );
    let events = collect_events(&server, 1).await;
    let events = settle_events(&server, events.len()).await;
    assert_eq!(
        0,
        count_of_type(&events, TYPE_CONFLICT),
        "no conflict event: {events:#?}",
    );
    storage.close().await;
}

fn recording_of(disc: u16, number: u16) -> String {
    format!("00000000-0000-4000-8000-{disc:06}{number:06}")
}

async fn seed_twelve_plus_ten(storage: &Storage, root: &str, with_recordings: bool) -> SeededAlbum {
    let seeded = seed_album(
        storage,
        root,
        ARTIST_MB,
        "Pink Floyd",
        "The Wall",
        1979,
        &[],
    )
    .await;
    let mut track_ids = Vec::with_capacity(22);
    for (disc, count) in [(1u16, 12u16), (2, 10)] {
        for number in 1..=count {
            let mb_id = with_recordings.then(|| {
                cider_core::MbId::try_from(recording_of(disc, number).as_str())
                    .expect("recording mbid")
            });
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: seeded.album_id,
                    mb_id,
                    disc_number: disc,
                    track_number: number,
                    title: format!("Song {disc}-{number}"),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
            track_ids.push(track.id);
        }
    }
    SeededAlbum {
        track_ids,
        ..seeded
    }
}

fn write_flat_edition(dir: &Path, with_recordings: bool, title_of: impl Fn(u16, u16) -> String) {
    for index in 1u16..=22 {
        let (disc, number) = if index <= 12 {
            (1, index)
        } else {
            (2, index - 12)
        };
        write_flac(
            &dir.join(format!("{index:02} Song.flac")),
            &AudioTags {
                disc: Some(1),
                track: Some(u32::from(index)),
                title: Some(leak(title_of(disc, number))),
                release_group: Some(ALBUM_RG),
                recording: with_recordings.then(|| leak(recording_of(disc, number))),
                ..AudioTags::default()
            },
        );
    }
}

async fn assert_every_slot_landed(
    storage: &Storage,
    seeded: &SeededAlbum,
    outcomes: &[MusicImportOutcome],
) {
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MusicImportOutcome::Imported { .. })),
        "every file of the flat edition lands: {outcomes:?}",
    );
    let slots = (1u16..=12)
        .map(|number| (1u16, number))
        .chain((1u16..=10).map(|number| (2, number)));
    for ((disc, number), &track_id) in slots.zip(&seeded.track_ids) {
        let files = storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("files");
        let suffix = format!("/{disc:02}-{number:02} - Song {disc}-{number}.flac");
        assert!(
            files.len() == 1 && files[0].path.ends_with(&suffix),
            "track {disc}-{number} holds its file: {files:?}",
        );
    }
}

#[tokio::test]
async fn a_flat_edition_of_a_two_disc_album_lands_by_recording_id() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, true).await;
    let (_dl, dir) = release_dir("The Wall [FLAC]");
    write_flat_edition(&dir, true, |disc, number| {
        if disc == 1 {
            format!("Song 1-{number}")
        } else {
            format!("Untitled Take {number}")
        }
    });
    let client = FakeDownloadClient::completed("hash-flat", "The Wall", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-flat",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_every_slot_landed(&storage, &seeded, &outcomes).await;
    storage.close().await;
}

#[tokio::test]
async fn a_flat_edition_without_recording_ids_lands_straight_through() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;
    let (_dl, dir) = release_dir("The Wall [FLAC]");
    write_flat_edition(&dir, false, |disc, number| format!("Song {disc}-{number}"));
    let client = FakeDownloadClient::completed("hash-flat", "The Wall", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-flat", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("import");

    assert_every_slot_landed(&storage, &seeded, &outcomes).await;
    storage.close().await;
}

async fn import_one(
    storage: &Storage,
    name: &str,
    length: Option<Duration>,
    tags: &AudioTags<'_>,
) -> MusicImportOutcome {
    let (_dl, dir) = release_dir("The Wall [FLAC]");
    let source = dir.join(name);
    media_files::write_tagged_flac(&source, length, tags);
    let client = FakeDownloadClient::completed("hash-one", "The Wall", dir);
    let (bus, _disp) = common::quiet_bus();
    let outcomes = MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-one",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    let [outcome] = <[MusicImportOutcome; 1]>::try_from(outcomes).expect("one file, one outcome");
    outcome
}

fn flat_thirteenth(title: &'static str) -> AudioTags<'static> {
    AudioTags {
        disc: Some(1),
        track: Some(13),
        title: Some(title),
        release_group: Some(ALBUM_RG),
        ..AudioTags::default()
    }
}

#[tokio::test]
async fn a_straight_through_number_whose_title_disagrees_is_not_placed() {
    for title in ["Something Else", "Song 2-1 (Live)"] {
        let TestStorage { storage, dir: _db } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let root = lib.path().to_string_lossy().into_owned();
        let seeded = seed_twelve_plus_ten(&storage, &root, false).await;

        let outcome = import_one(&storage, "13 Song.flac", None, &flat_thirteenth(title)).await;

        assert!(
            matches!(outcome, MusicImportOutcome::NoTrackMatch { .. }),
            "{title} lands nowhere: {outcome:?}",
        );
        let disc_two_first = storage
            .track_files()
            .by_track(seeded.track_ids[12])
            .await
            .expect("files");
        assert!(
            disc_two_first.is_empty(),
            "{title}: track 2-1 stays empty: {disc_two_first:?}",
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn a_missing_slot_lands_on_the_one_track_its_title_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;

    let outcome = import_one(
        &storage,
        "13 Song.flac",
        None,
        &AudioTags {
            disc: Some(1),
            track: Some(13),
            title: Some("Song 2-4"),
            album: Some("The Wall"),
            album_artist: Some("Pink Floyd"),
            ..AudioTags::default()
        },
    )
    .await;

    assert!(
        matches!(outcome, MusicImportOutcome::Imported { .. }),
        "the file lands: {outcome:?}",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[15])
        .await
        .expect("files");
    assert!(
        files.len() == 1 && files[0].path.ends_with("/02-04 - Song 2-4.flac"),
        "track 2-4 holds the file: {files:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_missing_slot_with_an_ambiguous_title_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Pink Floyd",
        "The Wall",
        1979,
        &[(1, 1, "Intro"), (2, 1, "Intro"), (2, 2, "Outro")],
    )
    .await;

    let outcome = import_one(
        &storage,
        "05 Intro.flac",
        None,
        &AudioTags {
            disc: Some(1),
            track: Some(5),
            title: Some("Intro"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    )
    .await;

    assert!(
        matches!(outcome, MusicImportOutcome::NoTrackMatch { .. }),
        "an ambiguous title lands nowhere: {outcome:?}",
    );
    storage.close().await;
}

// A file of the album's release group whose recording id and title name
// another track of the album lands on that track, not on the slot its number
// names.
#[tokio::test]
async fn a_file_whose_tags_name_another_track_takes_that_track_over_its_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, true).await;

    let outcome = import_one(
        &storage,
        "05 Song.flac",
        None,
        &AudioTags {
            disc: Some(1),
            track: Some(5),
            title: Some("Song 2-3"),
            release_group: Some(ALBUM_RG),
            recording: Some(leak(recording_of(2, 3))),
            ..AudioTags::default()
        },
    )
    .await;

    assert!(
        matches!(outcome, MusicImportOutcome::Imported { .. }),
        "the file lands: {outcome:?}",
    );
    let at_own_slot = storage
        .track_files()
        .by_track(seeded.track_ids[4])
        .await
        .expect("files");
    assert!(
        at_own_slot.is_empty(),
        "track 1-5 stays empty: {at_own_slot:?}"
    );
    let elsewhere = storage
        .track_files()
        .by_track(seeded.track_ids[14])
        .await
        .expect("files");
    assert_eq!(1, elsewhere.len(), "track 2-3 holds the file");
    storage.close().await;
}

#[tokio::test]
async fn a_relocated_file_yields_to_a_decorated_file_at_its_own_slot() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;
    let (_dl, dir) = release_dir("The Wall [FLAC]");
    for (name, number, title) in [
        ("05 Song.flac", 5, "Song 1-5 (2011 Remaster)"),
        ("30 Song.flac", 30, "Song 1-5"),
    ] {
        write_flac(
            &dir.join(name),
            &AudioTags {
                disc: Some(1),
                track: Some(number),
                title: Some(title),
                album: Some("The Wall"),
                album_artist: Some("Pink Floyd"),
                ..AudioTags::default()
            },
        );
    }
    let relocated = dir.join("30 Song.flac").display().to_string();
    let client = FakeDownloadClient::completed("hash-yield", "The Wall", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-yield",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(2, outcomes.len(), "one outcome per file: {outcomes:?}");
    assert!(
        matches!(outcomes[0], MusicImportOutcome::Imported { .. }),
        "the decorated file at its own slot lands: {outcomes:?}",
    );
    assert_eq!(
        &MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[4],
            source: relocated,
            duration_ms: None,
            held: false,
        },
        &outcomes[1],
        "the relocated file yields",
    );
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[4])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert!(
        paths.len() == 1 && paths[0].ends_with("/01-05 - Song 1-5.flac"),
        "track 1-5 holds the decorated file: {paths:?}",
    );
    storage.close().await;
}

fn flat_thirteenth_in_library(title: &'static str) -> AudioTags<'static> {
    AudioTags {
        album: Some("The Wall"),
        album_artist: Some("Pink Floyd"),
        ..flat_thirteenth(title)
    }
}

#[tokio::test]
async fn a_rescan_records_a_flat_numbered_file_on_its_real_disc() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;
    let folder = cider_import::album_destination_dir(
        lib.path(),
        "Pink Floyd",
        "The Wall",
        Some(1979),
        false,
        None,
    );
    let file = folder.join("13 Song.flac");
    write_flac(&file, &flat_thirteenth_in_library("Song 2-1"));

    let summary = cider_import::rescan_album(&storage, seeded.album_id, at(10))
        .await
        .expect("rescan");

    assert_eq!(
        cider_import::AlbumRescanSummary {
            pruned: 0,
            added: 1,
            ignored: 0,
            removed: 0,
        },
        summary,
    );
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[12])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        vec![file.display().to_string()],
        paths,
        "track 2-1 holds the file",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_refuses_a_relocated_file_for_a_track_holding_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;
    let held = lib.path().join("held").join("disc two opener.flac");
    hold_destination_for_track(&storage, &held.display().to_string(), seeded.track_ids[12]).await;
    let relocated = lib.path().join("dump").join("13 Song.flac");
    write_flac(&relocated, &flat_thirteenth_in_library("Song 2-1"));
    let album = load_album(&storage, seeded.album_id).await;

    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let outcomes = pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&relocated), at(5_000))
        .await
        .expect("adopt in place");

    assert_eq!(
        vec![MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[12],
            source: relocated.display().to_string(),
            duration_ms: None,
            held: true,
        }],
        outcomes,
        "the relocated file is not adopted onto a track holding a file",
    );
    let paths: Vec<String> = storage
        .track_files()
        .by_track(seeded.track_ids[12])
        .await
        .expect("files")
        .into_iter()
        .map(|file| file.path)
        .collect();
    assert_eq!(
        vec![held.display().to_string()],
        paths,
        "track 2-1 still holds only its own file",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_file_beyond_the_tracklist_is_not_called_a_duplicate() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let tracks: Vec<TrackSpec> = vec![
        (1, 1, "Track 1"),
        (1, 2, "Track 2"),
        (1, 3, "Track 3"),
        (1, 4, "Track 4"),
        (1, 5, "Track 5"),
        (1, 6, "Track 6"),
        (1, 8, "Track 8"),
        (1, 9, "Track 9"),
    ];
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &tracks,
    )
    .await;
    let seventh = storage
        .tracks()
        .create(&NewTrack {
            album_id: seeded.album_id,
            mb_id: None,
            disc_number: 1,
            track_number: 7,
            title: "Lay It Down Re-Smoked".to_owned(),
            duration_ms: Some(407_000),
        })
        .await
        .expect("track 7");
    let folder = lib.path().join("Radiohead").join("OK Computer");
    let recorded = folder.join("07 Lay It Down Re-Smoked.flac");
    record_on_disk(
        &storage,
        seventh.id,
        &recorded,
        Some(Duration::from_secs(407)),
        &rescan_fixture_tags("Lay It Down Re-Smoked"),
    )
    .await;
    let beyond = folder.join("10 Lay It Down Re-Smoked.flac");
    media_files::write_tagged_flac(
        &beyond,
        Some(Duration::from_millis(311_500)),
        &AudioTags {
            track: Some(10),
            recording: Some("20c0c0c0-0000-4000-8000-000000000010"),
            ..rescan_fixture_tags("Lay It Down Re-Smoked")
        },
    );

    let outcomes = adopt_files(&storage, seeded.album_id, &[recorded, beyond.clone()]).await;

    assert_eq!(
        vec![MusicImportOutcome::NoTrackMatch {
            source: beyond.display().to_string(),
        }],
        outcomes,
        "a title naming a held track of another length is no duplicate of it",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_missing_slot_with_a_shared_recording_id_is_refused() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Pink Floyd",
        "The Wall",
        1979,
        &[],
    )
    .await;
    let shared = recording_of(1, 1);
    for (number, title) in [(1u16, "Intro"), (2, "Intro Reprise")] {
        storage
            .tracks()
            .create(&NewTrack {
                album_id: seeded.album_id,
                mb_id: Some(cider_core::MbId::try_from(shared.as_str()).expect("recording mbid")),
                disc_number: 1,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
    }

    let outcome = import_one(
        &storage,
        "05 Untitled.flac",
        None,
        &AudioTags {
            disc: Some(1),
            track: Some(5),
            title: Some("Untitled"),
            release_group: Some(ALBUM_RG),
            recording: Some(leak(shared.clone())),
            ..AudioTags::default()
        },
    )
    .await;

    assert!(
        matches!(outcome, MusicImportOutcome::NoTrackMatch { .. }),
        "a shared recording id lands nowhere: {outcome:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_disc_two_file_numbered_straight_through_lands_on_its_real_slot() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_twelve_plus_ten(&storage, &root, false).await;

    let outcome = import_one(
        &storage,
        "13 Song.flac",
        None,
        &AudioTags {
            disc: Some(2),
            ..flat_thirteenth("Song 2-1 (120321_01)")
        },
    )
    .await;

    assert!(
        matches!(outcome, MusicImportOutcome::Imported { .. }),
        "the file lands: {outcome:?}",
    );
    let files = storage
        .track_files()
        .by_track(seeded.track_ids[12])
        .await
        .expect("files");
    assert_eq!(1, files.len(), "track 2-1 holds the file: {files:?}");
    storage.close().await;
}

#[tokio::test]
async fn a_refused_file_explains_its_slot_and_why_no_track_took_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    let untitled_slot = dir.join("02 Karma Police.flac");
    write_flac(
        &untitled_slot,
        &AudioTags {
            track: Some(2),
            title: Some("Karma Police"),
            ..AudioTags::default()
        },
    );
    let past_the_album = dir.join("1-07 Lucky.flac");
    write_flac(
        &past_the_album,
        &AudioTags {
            title: Some("Lucky"),
            ..AudioTags::default()
        },
    );
    let unnumbered = dir.join("Hidden.flac");
    write_flac(
        &unnumbered,
        &AudioTags {
            title: Some("Hidden"),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-refused", "OK Computer", dir);
    let (_server, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let refused = pipeline
        .on_download_complete(
            &client,
            "hash-refused",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import")
        .iter()
        .filter(|outcome| matches!(outcome, MusicImportOutcome::NoTrackMatch { .. }))
        .count();
    let mut explained = Vec::new();
    for file in [&untitled_slot, &past_the_album, &unnumbered] {
        explained.push(
            pipeline
                .explain_refusal(file, seeded.album_id)
                .await
                .expect("explain"),
        );
    }
    explained.push(
        pipeline
            .explain_refusal(&untitled_slot, seeded.album_id + 1)
            .await
            .expect("explain against a missing album"),
    );

    let refusal = |track, tag_title: &str, slot_title: Option<&str>, reason| TrackRefusal {
        disc: 1,
        track,
        tag_title: Some(tag_title.to_owned()),
        slot_title: slot_title.map(str::to_owned),
        reason,
    };
    assert_eq!(
        (
            3,
            vec![
                refusal(
                    Some(2),
                    "Karma Police",
                    Some("Paranoid Android"),
                    RefusalReason::TitleDisagrees
                ),
                refusal(Some(7), "Lucky", None, RefusalReason::NoSlot),
                refusal(None, "Hidden", None, RefusalReason::NoTrackNumber),
                refusal(Some(2), "Karma Police", None, RefusalReason::NoAlbum),
            ],
        ),
        (refused, explained),
        "every file is refused, and each explains the slot it resolved to and why",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_adopted_file_without_tags_is_refused_for_carrying_no_title() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let album = load_album(&storage, seeded.album_id).await;
    let untagged = lib.path().join("dump").join("01.Radiohead - Airbag.flac");
    write_flac(&untagged, &AudioTags::default());
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());

    let outcomes = pipeline
        .adopt_album_in_place(&album, std::slice::from_ref(&untagged), at(5_000))
        .await
        .expect("adopt in place");
    let explained = pipeline
        .explain_refusal(&untagged, seeded.album_id)
        .await
        .expect("explain");

    assert_eq!(
        (
            vec![MusicImportOutcome::NoTrackMatch {
                source: untagged.display().to_string(),
            }],
            TrackRefusal {
                disc: 1,
                track: Some(1),
                tag_title: None,
                slot_title: Some("Airbag".to_owned()),
                reason: RefusalReason::Untitled,
            },
        ),
        (outcomes, explained),
        "an untagged file of an adopted folder is refused for carrying no title",
    );
    storage.close().await;
}

fn landed_tracks(outcomes: &[MusicImportOutcome]) -> Vec<Option<i64>> {
    outcomes
        .iter()
        .map(|outcome| match outcome {
            MusicImportOutcome::Imported { landed, .. } => Some(landed.track_id),
            _ => None,
        })
        .collect()
}

async fn seed_in_library(
    storage: &Storage,
    artist: &str,
    album: &str,
    tracks: &[TrackSpec],
) -> (SeededAlbum, TempDir) {
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(storage, &root, ARTIST_MB, artist, album, 2012, tracks).await;
    (seeded, lib)
}

#[tokio::test]
async fn a_title_in_either_unicode_form_or_a_folded_letter_slots_onto_its_track() {
    for (slot_title, file_title) in [
        ("Telall\u{e1}s", "Telalla\u{301}s"),
        ("Telalla\u{301}s", "Telall\u{e1}s"),
        ("Bj\u{f8}rndal", "Bj\u{f6}rndal"),
        ("Stra\u{df}e", "Strasse"),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let (seeded, _lib) = seed_in_library(
            &storage,
            "Nicolas Jaar",
            "Telas",
            &[
                (1, 1, "Telahora"),
                (1, 2, "Telencima"),
                (1, 3, leak(slot_title.to_owned())),
                (1, 4, "Telquiero"),
            ],
        )
        .await;

        let outcome = import_one(
            &storage,
            "03 Track.flac",
            None,
            &AudioTags {
                track: Some(3),
                title: Some(leak(file_title.to_owned())),
                album: Some("Telas"),
                album_artist: Some("Nicolas Jaar"),
                ..AudioTags::default()
            },
        )
        .await;

        assert_eq!(
            vec![Some(seeded.track_ids[2])],
            landed_tracks(&[outcome]),
            "{file_title:?} lands on {slot_title:?}",
        );
        storage.close().await;
    }
}

async fn import_targeted(
    storage: &Storage,
    album_id: i64,
    files: &[(&str, AudioTags<'_>)],
) -> Vec<MusicImportOutcome> {
    let (_dl, dir) = release_dir("Release [FLAC]");
    for (name, tags) in files {
        write_flac(&dir.join(name), tags);
    }
    let client = FakeDownloadClient::completed("hash-release", "Release", dir);
    let (bus, _disp) = common::quiet_bus();
    let hint = AlbumMatchHint {
        album_id: Some(album_id),
        grab_id: None,
    };
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-release",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import")
}

#[tokio::test]
async fn untagged_files_named_after_their_artist_land_at_the_number_after_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_in_library(
        &storage,
        "Skeewiff",
        "The Fabulous Funky Remixes",
        &[(1, 1, "First"), (1, 2, "Second"), (1, 3, "Third")],
    )
    .await;

    let outcomes = import_targeted(
        &storage,
        seeded.album_id,
        &[
            ("skeewiff - 01 First.flac", AudioTags::default()),
            ("skeewiff - 02 Second.flac", AudioTags::default()),
            ("skeewiff - 03 Third.flac", AudioTags::default()),
        ],
    )
    .await;

    assert_eq!(
        seeded
            .track_ids
            .iter()
            .copied()
            .map(Some)
            .collect::<Vec<_>>(),
        landed_tracks(&outcomes),
        "every file lands at its number: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_four_digit_disc_and_track_name_lands_on_its_disc_and_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_in_library(
        &storage,
        "Sigma",
        "London Sound",
        &[
            (1, 1, "First"),
            (1, 2, "Second"),
            (2, 1, "Third"),
            (2, 2, "Fourth"),
        ],
    )
    .await;

    let outcomes = import_targeted(
        &storage,
        seeded.album_id,
        &[
            ("0102 Second.flac", AudioTags::default()),
            ("0201 Third.flac", AudioTags::default()),
        ],
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[1]), Some(seeded.track_ids[2])],
        landed_tracks(&outcomes),
        "0102 lands on 1-2 and 0201 on 2-1: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_year_in_the_name_is_never_read_as_a_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_in_library(
        &storage,
        "Sigma",
        "London Sound",
        &[(1, 1, "First"), (1, 2, "Second"), (1, 3, "Third")],
    )
    .await;

    let outcomes = import_targeted(
        &storage,
        seeded.album_id,
        &[("1999 - 02 Second.flac", AudioTags::default())],
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[1])],
        landed_tracks(&outcomes),
        "the file lands on track 2: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_disc_track_pair_inside_the_name_names_the_disc() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_in_library(
        &storage,
        "Orchestral Manoeuvres in the Dark",
        "Junk Culture",
        &[(1, 1, "First"), (2, 1, "Bonus")],
    )
    .await;

    let outcomes = import_targeted(
        &storage,
        seeded.album_id,
        &[(
            "Orchestral Manoeuvres in the Dark_02-01_Bonus.flac",
            AudioTags {
                track: Some(1),
                ..AudioTags::default()
            },
        )],
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[1])],
        landed_tracks(&outcomes),
        "the file lands on 2-1: {outcomes:?}",
    );
    storage.close().await;
}

fn narrows_file(number: u32, title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(number),
        title: Some(title),
        album: Some("The Narrows"),
        album_artist: Some("Brock Berrigan"),
        ..AudioTags::default()
    }
}

async fn seed_narrows(storage: &Storage) -> (SeededAlbum, TempDir) {
    seed_in_library(
        storage,
        "Brock Berrigan",
        "The Narrows",
        &[
            (1, 1, "First"),
            (1, 2, "Second"),
            (1, 3, "Third"),
            (1, 4, "Fourth"),
        ],
    )
    .await
}

#[tokio::test]
async fn a_renumbered_file_lands_on_the_one_unfilled_track_its_title_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_narrows(&storage).await;
    let (_dl, dir) = release_dir("The Narrows [FLAC]");
    for (name, number, title) in [
        ("01 Second.flac", 1, "Second"),
        ("02 First.flac", 2, "First"),
        ("03 Third.flac", 3, "Third"),
    ] {
        write_flac(&dir.join(name), &narrows_file(number, title));
    }
    let client = FakeDownloadClient::completed("hash-narrows", "The Narrows", dir);
    let (bus, _disp) = common::quiet_bus();

    let outcomes = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-narrows",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![
            Some(seeded.track_ids[1]),
            Some(seeded.track_ids[0]),
            Some(seeded.track_ids[2]),
        ],
        landed_tracks(&outcomes),
        "each file lands on the track its title names: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_renumbered_file_never_lands_on_a_track_holding_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_narrows(&storage).await;
    storage
        .track_files()
        .insert(&track_file(
            seeded.track_ids[1],
            "/music/Brock Berrigan/The Narrows/02 - Second.flac".to_owned(),
            1,
            None,
            None,
            at(1_000),
        ))
        .await
        .expect("held file");

    let outcome = import_one(&storage, "01 Second.flac", None, &narrows_file(1, "Second")).await;

    assert!(
        matches!(outcome, MusicImportOutcome::NoTrackMatch { .. }),
        "the file lands nowhere: {outcome:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_renumbered_file_yields_to_the_file_numbered_to_its_track() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, _lib) = seed_narrows(&storage).await;
    let (_dl, dir) = release_dir("The Narrows [FLAC]");
    write_flac(&dir.join("01 Second.flac"), &narrows_file(1, "Second"));
    write_flac(&dir.join("02 Second.flac"), &narrows_file(2, "Second"));
    let renumbered = dir.join("01 Second.flac").display().to_string();
    let client = FakeDownloadClient::completed("hash-narrows", "The Narrows", dir);
    let (bus, _disp) = common::quiet_bus();

    let outcomes = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-narrows",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![None, Some(seeded.track_ids[1])],
        landed_tracks(&outcomes),
        "the file numbered to the track lands: {outcomes:?}",
    );
    assert_eq!(
        MusicImportOutcome::ContestedSlot {
            album_id: seeded.album_id,
            track_id: seeded.track_ids[1],
            source: renumbered,
            duration_ms: None,
            held: false,
        },
        outcomes[0],
        "the renumbered file yields",
    );
    storage.close().await;
}

async fn adopt_narrows_file(
    storage: &Storage,
    album_id: i64,
    file: &Path,
) -> Vec<MusicImportOutcome> {
    write_flac(file, &narrows_file(1, "Second"));
    let album = load_album(storage, album_id).await;
    let (bus, _disp) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(&album, &[file.to_path_buf()], at(5_000))
        .await
        .expect("adopt in place")
}

#[tokio::test]
async fn adopt_album_in_place_renumbers_a_file_onto_the_track_its_title_names() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_narrows(&storage).await;

    let outcomes = adopt_narrows_file(
        &storage,
        seeded.album_id,
        &lib.path().join("dump").join("01 Second.flac"),
    )
    .await;

    assert_eq!(
        vec![Some(seeded.track_ids[1])],
        landed_tracks(&outcomes),
        "the file lands on track 2: {outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn adopt_album_in_place_never_renumbers_a_file_onto_a_track_holding_a_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (seeded, lib) = seed_narrows(&storage).await;
    let held = lib.path().join("held").join("second.flac");
    hold_destination_for_track(&storage, &held.display().to_string(), seeded.track_ids[1]).await;

    let outcomes = adopt_narrows_file(
        &storage,
        seeded.album_id,
        &lib.path().join("dump").join("01 Second.flac"),
    )
    .await;

    assert!(
        matches!(
            outcomes.as_slice(),
            [MusicImportOutcome::NoTrackMatch { .. }]
        ),
        "the file lands nowhere: {outcomes:?}",
    );
    storage.close().await;
}

async fn seed_with_second(storage: &Storage, slot_title: &'static str) -> (SeededAlbum, TempDir) {
    seed_in_library(
        storage,
        "Tame Impala",
        "Currents",
        &[(1, 1, "First"), (1, 2, slot_title), (1, 3, "Third")],
    )
    .await
}

async fn import_second(
    storage: &Storage,
    title: &'static str,
    duration_ms: Option<u64>,
) -> Option<i64> {
    let outcome = import_one(
        storage,
        "02 Track.flac",
        duration_ms.map(Duration::from_millis),
        &AudioTags {
            track: Some(2),
            title: Some(title),
            album: Some("Currents"),
            album_artist: Some("Tame Impala"),
            ..AudioTags::default()
        },
    )
    .await;
    landed_tracks(&[outcome])[0]
}

#[tokio::test]
async fn part_numbers_agree_however_they_are_spelled() {
    for (slot_title, file_title) in [
        ("Hazel Part Two", "Hazel Pt. 2"),
        ("Hazel [Part One]", "Hazel Pt. 1"),
        ("Hazel Pt. 2", "Hazel Part 2"),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let (seeded, _lib) = seed_with_second(&storage, slot_title).await;

        assert_eq!(
            Some(seeded.track_ids[1]),
            import_second(&storage, file_title, None).await,
            "{file_title:?} lands on {slot_title:?}",
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn different_part_numbers_never_agree() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (_seeded, _lib) = seed_with_second(&storage, "Hazel Part Two").await;

    assert_eq!(
        None,
        import_second(&storage, "Hazel Pt. 1", Some(200_000)).await,
        "part 1 never lands on part 2",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_untitled_placeholder_takes_the_numbered_file_of_its_length() {
    for (duration_ms, lands) in [
        (Some(201_900), true),
        (Some(198_100), true),
        (Some(202_100), false),
        (None, false),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let (seeded, _lib) = seed_with_second(&storage, "[untitled]").await;

        assert_eq!(
            lands.then_some(seeded.track_ids[1]),
            import_second(&storage, "Hidden", duration_ms).await,
            "a file {duration_ms:?} ms long against a 200 s placeholder",
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn a_one_letter_typo_lands_at_its_own_slot_at_the_tracks_length() {
    for (slot_title, file_title, duration_ms, lands) in [
        ("Know", "Knows", Some(201_500), true),
        ("Quiet Dawn", "Quiet Down", Some(200_000), true),
        ("Fontainebleau", "Fontainbleau", Some(199_000), true),
        ("Know", "Knows", Some(203_000), false),
        ("Know", "Knows", None, false),
        ("Life", "Live", Some(200_000), false),
        ("Know", "Knew It", Some(200_000), false),
    ] {
        let TestStorage { storage, dir: _db } = storage().await;
        let (seeded, _lib) = seed_with_second(&storage, slot_title).await;

        assert_eq!(
            lands.then_some(seeded.track_ids[1]),
            import_second(&storage, file_title, duration_ms).await,
            "{file_title:?} ({duration_ms:?} ms) against {slot_title:?}",
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn a_failing_plex_refresh_still_imports_the_album() {
    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    let TestStorage { storage, dir: _db } = storage().await;
    let staged = staged_one_track_album(&storage, "hash-plex-500").await;
    let server = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Music)];
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default());

    pipeline
        .on_download_complete(
            &staged.client,
            "hash-plex-500",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import completes despite a failing plex refresh");

    let landed = storage
        .track_files()
        .by_track(staged.track_id)
        .await
        .expect("the landed file reads back");
    assert_eq!(1, landed.len(), "the imported track file row is present");
    let received = server
        .received_requests()
        .await
        .expect("request recording is on");
    assert_eq!(1, received.len(), "the refresh reached plex and failed");
    storage.close().await;
}

// The music twin of tv_pipeline.rs's `a_hung_plex_refresh_does_not_stall_the_import`:
// real clock by necessity, the stall lives in the wiremock response, and
// the margin is wide (a 2s stall vs a 50ms bound, asserted under 1s).
#[cfg(feature = "test-util")]
#[tokio::test]
async fn a_hung_plex_refresh_does_not_stall_the_album_import() {
    use std::time::Instant;

    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    const PLEX_STALL: Duration = Duration::from_secs(2);
    const REFRESH_TIMEOUT: Duration = Duration::from_millis(50);

    let TestStorage { storage, dir: _db } = storage().await;
    let staged = staged_one_track_album(&storage, "hash-plex-hung").await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(PLEX_STALL))
        .mount(&server)
        .await;
    let notifiers = [common::plex_notifier(&server, MediaType::Music)];
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default())
        .with_refresh_timeout(REFRESH_TIMEOUT);

    let started = Instant::now();
    pipeline
        .on_download_complete(
            &staged.client,
            "hash-plex-hung",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import completes despite a hung plex refresh");
    let elapsed = started.elapsed();

    let landed = storage
        .track_files()
        .by_track(staged.track_id)
        .await
        .expect("the landed file reads back");
    assert_eq!(1, landed.len(), "the imported track file landed");
    assert!(
        elapsed < Duration::from_secs(1),
        "the refresh timeout bounded the import ({elapsed:?}); a hung plex would have taken {PLEX_STALL:?}",
    );
    storage.close().await;
}

struct StagedAlbum {
    client: FakeDownloadClient,
    track_id: i64,
    // The library root, removed on drop.
    _library: TempDir,
    // The download directory, removed on drop.
    _download: TempDir,
}

async fn staged_one_track_album(storage: &Storage, external_id: &str) -> StagedAlbum {
    let library = TempDir::new().expect("library dir");
    let root = library.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (download, dir) = release_dir("OK Computer (1997) [FLAC]");
    write_flac(
        &dir.join("01 Airbag.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            release_group: Some(ALBUM_RG),
            ..AudioTags::default()
        },
    );
    StagedAlbum {
        client: FakeDownloadClient::completed(external_id, "OK Computer", dir),
        track_id: seeded.track_ids[0],
        _library: library,
        _download: download,
    }
}

struct ListedTrack {
    disc: u16,
    number: u16,
    title: &'static str,
    recording: Option<&'static str>,
    length_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
struct OutcomeCounts {
    imported: usize,
    contested: usize,
    unmatched: usize,
    conflict: usize,
}

const AGONY_AND_ECSTASY_TRACKS: [ListedTrack; 5] = [
    ListedTrack {
        disc: 1,
        number: 1,
        title: "The Agony & The Ecstasy",
        recording: None,
        length_ms: 377_000,
    },
    ListedTrack {
        disc: 1,
        number: 2,
        title: "The Road Goes on Forever",
        recording: None,
        length_ms: 341_000,
    },
    ListedTrack {
        disc: 1,
        number: 3,
        title: "Wish You Were Here",
        recording: None,
        length_ms: 349_000,
    },
    ListedTrack {
        disc: 1,
        number: 4,
        title: "Almost Human",
        recording: None,
        length_ms: 333_000,
    },
    ListedTrack {
        disc: 1,
        number: 5,
        title: "The Only Way There",
        recording: None,
        length_ms: 307_000,
    },
];

const COCAINE_DIANA: &str = "17a0620d-fc88-4ae0-ab01-3009ae0f3320";

const LUCYS_TALKING: &str = "e2bf4b7b-0633-4b3d-ba0b-9b515b167c10";

const KID_LOCO_TRACKS: [ListedTrack; 2] = [
    ListedTrack {
        disc: 1,
        number: 1,
        title: "Cocaine Diana",
        recording: Some(COCAINE_DIANA),
        length_ms: 264_506,
    },
    ListedTrack {
        disc: 1,
        number: 2,
        title: "Lucy's Talking",
        recording: Some(LUCYS_TALKING),
        length_ms: 258_226,
    },
];

async fn seed_listed_tracks(storage: &Storage, album_id: i64, tracks: &[ListedTrack]) -> Vec<i64> {
    let mut ids = Vec::with_capacity(tracks.len());
    for &ListedTrack {
        disc,
        number,
        title,
        recording,
        length_ms,
    } in tracks
    {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: recording
                    .map(|recording| cider_core::MbId::try_from(recording).expect("recording")),
                disc_number: disc,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(length_ms),
            })
            .await
            .expect("track");
        ids.push(track.id);
    }
    ids
}

async fn files_per_track(storage: &Storage, track_ids: &[i64]) -> Vec<usize> {
    let mut counts = Vec::with_capacity(track_ids.len());
    for &track_id in track_ids {
        counts.push(
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .len(),
        );
    }
    counts
}

fn outcome_counts(outcomes: &[MusicImportOutcome]) -> OutcomeCounts {
    let mut counts = OutcomeCounts {
        imported: 0,
        contested: 0,
        unmatched: 0,
        conflict: 0,
    };
    for outcome in outcomes {
        match outcome {
            MusicImportOutcome::Imported { .. } => counts.imported += 1,
            MusicImportOutcome::ContestedSlot { .. } => counts.contested += 1,
            MusicImportOutcome::NoTrackMatch { .. } => counts.unmatched += 1,
            MusicImportOutcome::Conflict { .. } => counts.conflict += 1,
            _ => {}
        }
    }
    counts
}

// A targeted artist pack's sibling folder, tagged with another album's
// release group, never lands on the grabbed album by its track number.
#[tokio::test]
async fn a_targeted_file_tagged_with_another_release_group_never_lands_by_its_number() {
    const KID_A_RG: &str = "8b9f5a7e-1c2d-4e3f-9a8b-7c6d5e4f3a2b";
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag"), (1, 2, "Paranoid Android")],
    )
    .await;
    let (_dl, dir) = release_dir("Radiohead - Discography [FLAC]");
    write_flac(
        &dir.join("Kid A")
            .join("01 Everything in Its Right Place.flac"),
        &AudioTags {
            track: Some(1),
            title: Some("Everything in Its Right Place"),
            album: Some("Kid A"),
            album_artist: Some("Radiohead"),
            release_group: Some(KID_A_RG),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-pack", "Radiohead - Discography", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-pack", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 0,
                contested: 0,
                unmatched: 1,
                conflict: 0
            },
            vec![0, 0]
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &seeded.track_ids).await,
        ),
        "Kid A's opener is no track of OK Computer, so it lands nowhere: {outcomes:?}",
    );
    storage.close().await;
}

// A file of the album's own release group whose recording id and length
// name another track (an edition in another order) lands on that track, never
// on the one its number names.
#[tokio::test]
async fn a_file_whose_recording_names_another_track_lands_on_that_track() {
    const REMIX_20SYL: &str = "af302495-00b2-4f18-9e7b-76f14f550538";
    const REMIX_KANIA: &str = "b2fcc254-8565-4dae-9108-0e5507eaebae";
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "ODESZA",
        "It's Only (remixes)",
        2016,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(
        &storage,
        seeded.album_id,
        &[
            ListedTrack {
                disc: 1,
                number: 1,
                title: "It's Only (20syl remix)",
                recording: Some(REMIX_20SYL),
                length_ms: 241_000,
            },
            ListedTrack {
                disc: 1,
                number: 2,
                title: "It's Only (Kania remix)",
                recording: Some(REMIX_KANIA),
                length_ms: 351_000,
            },
        ],
    )
    .await;
    let (_dl, dir) = release_dir("ODESZA - It's Only (remixes)");
    media_files::write_tagged_flac(
        &dir.join("01 - It's Only (Kania remix).flac"),
        Some(Duration::from_millis(351_698)),
        &AudioTags {
            track: Some(1),
            title: Some("It's Only (Kania remix)"),
            release_group: Some(ALBUM_RG),
            recording: Some(REMIX_KANIA),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-odesza", "It's Only (remixes)", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-odesza",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        vec![0, 1],
        files_per_track(&storage, &track_ids).await,
        "the Kania remix is track 2's recording at track 2's length, so it lands there and \
         never as the 20syl remix: {outcomes:?}",
    );
    storage.close().await;
}

// A file whose tags (title and recording id) name another track while its
// length agrees with the track its number names lands nowhere, and the
// refusal says its title disagrees with its own slot: tags and length naming
// two tracks leave it to be placed by hand.
#[tokio::test]
async fn a_file_whose_tags_and_length_name_two_tracks_lands_nowhere() {
    const EDITION_ONLY: &str = "eaea27e8-2bc4-4c7b-b46e-59028118aa69";
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Kid Loco",
        "Kill Your Darlings",
        2001,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(&storage, seeded.album_id, &KID_LOCO_TRACKS).await;
    let (_dl, dir) = release_dir("Kid Loco - Kill Your Darlings");
    let first = dir.join("01 - Lucy's Talking.flac");
    for (path, number, title, recording, length_ms) in [
        (
            first.clone(),
            1_u32,
            "Lucy's Talking",
            LUCYS_TALKING,
            264_440_u64,
        ),
        (
            dir.join("02 - Cocaine Diana.flac"),
            2,
            "Cocaine Diana",
            EDITION_ONLY,
            258_853,
        ),
    ] {
        media_files::write_tagged_flac(
            &path,
            Some(Duration::from_millis(length_ms)),
            &AudioTags {
                track: Some(number),
                title: Some(title),
                release_group: Some(ALBUM_RG),
                recording: Some(recording),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-kid-loco", "Kill Your Darlings", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-kid-loco",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");
    let refusal = pipeline
        .explain_refusal(&first, seeded.album_id)
        .await
        .expect("the refusal is explained");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 0,
                contested: 0,
                unmatched: 2,
                conflict: 0
            },
            vec![0, 0],
            (
                RefusalReason::TitleDisagrees,
                Some("Lucy's Talking".to_owned()),
                Some("Cocaine Diana".to_owned()),
            ),
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &track_ids).await,
            (refusal.reason, refusal.tag_title, refusal.slot_title),
        ),
        "each file's title names the other track while its length matches its own, so \
         neither lands: {outcomes:?}",
    );
    storage.close().await;
}

// In a targeted download whose numbered files nearly all
// agree with their tracks' MusicBrainz lengths, each lands at its number
// whatever its title tag says (here the tagger wrote the number and the
// artist credit into every title).
#[tokio::test]
async fn a_targeted_download_whose_lengths_agree_lands_each_file_at_its_number() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "High Contrast",
        "The Agony & The Ecstasy",
        2022,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(&storage, seeded.album_id, &AGONY_AND_ECSTASY_TRACKS).await;
    let (_dl, dir) = release_dir("The Agony & The Ecstasy");
    for (number, title, length_ms) in [
        (
            1_u32,
            "01 - High Contrast feat. Selah Corbin - The Agony & The Ecstasy",
            377_340_u64,
        ),
        (2, "02 - High Contrast - The Road Goes on Forever", 341_496),
        (
            3,
            "03 - High Contrast feat. Selah Corbin - Wish You Were Here",
            349_044,
        ),
        (
            4,
            "04 - High Contrast feat. Clare Maguire - Almost Human",
            333_346,
        ),
        (
            5,
            "05 - High Contrast feat. Selah Corbin - The Only Way There",
            307_401,
        ),
    ] {
        media_files::write_tagged_flac(
            &dir.join(format!("{title}.flac")),
            Some(Duration::from_millis(length_ms)),
            &AudioTags {
                track: Some(number),
                title: Some(title),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-agony", "The Agony & The Ecstasy", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-agony",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 5,
                contested: 0,
                unmatched: 0,
                conflict: 0
            },
            vec![1; 5]
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &track_ids).await,
        ),
        "every file is within 2 s of its track's length, so each lands at its number: \
         {outcomes:?}",
    );
    storage.close().await;
}

const NOCTURNAL_ACTIVITY_TRACKS: [ListedTrack; 7] = [
    ListedTrack {
        disc: 1,
        number: 1,
        title: "Not Just Anybody (Atjazz Flugelhorn remix)",
        recording: None,
        length_ms: 364_000,
    },
    ListedTrack {
        disc: 1,
        number: 2,
        title: "Vai Viver a Vida (Tom & Joyce 80's Funk remix)",
        recording: None,
        length_ms: 329_000,
    },
    ListedTrack {
        disc: 1,
        number: 4,
        title: "Trailing in the Wake (Only Child Re-Tread)",
        recording: None,
        length_ms: 340_000,
    },
    ListedTrack {
        disc: 1,
        number: 5,
        title: "Flashlight (Rae & Christian Cover)",
        recording: None,
        length_ms: 268_000,
    },
    ListedTrack {
        disc: 1,
        number: 7,
        title: "It Ain't Nothing Like (Nextmen remix)",
        recording: None,
        length_ms: 259_000,
    },
    ListedTrack {
        disc: 1,
        number: 8,
        title: "Let It Go (Groove Armada's Country House mix)",
        recording: None,
        length_ms: 263_000,
    },
    ListedTrack {
        disc: 1,
        number: 10,
        title: "Hold Us Down (Faze Action Reggae remix)",
        recording: None,
        length_ms: 305_000,
    },
];

// An old scene rip: no number in its tags, a title tag cut at 30 characters,
// its number only at the start of each name.
#[tokio::test]
async fn a_targeted_scene_rip_whose_lengths_agree_lands_at_its_numbers() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Rae & Christian",
        "Nocturnal Activity",
        2001,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(&storage, seeded.album_id, &NOCTURNAL_ACTIVITY_TRACKS).await;
    let (_dl, dir) = release_dir("Nocturnal Activity");
    for (stem, title, length_ms) in [
        (
            "01-r_and_c--not_just_anyone_(atjazz_flugelhorn_remix)-sb",
            "Not Just Anyone Feat. Kate Rog",
            364_081_u64,
        ),
        (
            "02-r_and_c--vai_viver_a_vida_(tom_and_joyces_80s_funk_remix)-sb",
            "Vai Viver A Vida Feat. Tania M",
            329_364,
        ),
        (
            "04-r_and_c--trailing_in_the_wake_(only_child_retread)-sb",
            "Trailing in the Wake (Only Chi",
            339_864,
        ),
        (
            "05-r_and_c--flashlight_(rae_and_christian_cover)-sb",
            "Flashlight (Rae and Christian ",
            267_714,
        ),
        (
            "07-r_and_c--it_aint_nothin_like_(nextmen_remix)-sb",
            "It Ain't Nothin Like Feat. the",
            259_277,
        ),
        (
            "08-r_and_c--let_it_go_(groove_armadas_country_house_remix)-sb",
            "Let it Go Feat the Pharcyde (G",
            263_222,
        ),
        (
            "10-r_and_c--hold_us_down_(faze_action_reggae_remix)-sb",
            "Hold Us Down Feat. the Congos ",
            305_200,
        ),
    ] {
        media_files::write_tagged_flac(
            &dir.join(format!("{stem}.flac")),
            Some(Duration::from_millis(length_ms)),
            &AudioTags {
                title: Some(title),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-scene", "Nocturnal Activity", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-scene",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 7,
                contested: 0,
                unmatched: 0,
                conflict: 0
            },
            vec![1; 7]
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &track_ids).await,
        ),
        "each name's leading number places its file, and its length agreeing lands it: \
         {outcomes:?}",
    );
    storage.close().await;
}

// In a download whose lengths agree, a file whose title names a version its
// track's title does not stays off that track; the others still land.
#[tokio::test]
async fn a_measured_download_never_lands_a_file_naming_another_version() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "High Contrast",
        "The Agony & The Ecstasy",
        2022,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(&storage, seeded.album_id, &AGONY_AND_ECSTASY_TRACKS).await;
    let (_dl, dir) = release_dir("The Agony & The Ecstasy");
    for (number, title, length_ms) in [
        (
            1_u32,
            "01 - High Contrast - The Agony & The Ecstasy",
            377_340_u64,
        ),
        (2, "02 - High Contrast - The Road Goes on Forever", 341_496),
        (3, "03 - High Contrast - Wish You Were Here", 349_044),
        (4, "04 - High Contrast - Almost Human", 333_346),
        (5, "05 - High Contrast - The Only Way There (Live)", 307_401),
    ] {
        media_files::write_tagged_flac(
            &dir.join(format!("{title}.flac")),
            Some(Duration::from_millis(length_ms)),
            &AudioTags {
                track: Some(number),
                title: Some(title),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-live", "The Agony & The Ecstasy", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-live", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 4,
                contested: 0,
                unmatched: 1,
                conflict: 0
            },
            vec![1, 1, 1, 1, 0]
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &track_ids).await,
        ),
        "the live file names a version track 5 is not, so only the other four land: \
         {outcomes:?}",
    );
    storage.close().await;
}

const PROJECT_REVOLUTION_TRACKS: [ListedTrack; 17] = [
    listed(1, "Cure for the Itch", 156_786),
    listed(2, "By Myself (Marilyn Manson remix)", 264_893),
    listed(3, "Mike", 6_000),
    listed(4, "Hit the Floor (Noise Instrumental Project)", 169_120),
    listed(5, "In the End (club remix)", 479_280),
    listed(6, "Giving In", 236_933),
    listed(
        7,
        "A Place for My Head (Long Down Vocal Instrumental Mix Project)",
        224_826,
    ),
    listed(8, "My December (Down Mix Instrumental Project)", 196_026),
    listed(9, "Session.wav", 143_920),
    listed(10, "In the End (Down Mix Instrumental Project)", 208_360),
    listed(11, "It\u{2019}s Going Down", 244_120),
    listed(
        12,
        "One Step Closer (Cut Off Instrumental Project)",
        246_200,
    ),
    listed(13, "Crawling (Down Beat Instrumental Project)", 246_586),
    listed(14, "Faint (Beat Only Instrumental Project)", 154_866),
    listed(15, "Papercut (Rewind Instrumental Project)", 190_053),
    listed(16, "In the End (Techno remix)", 381_453),
    listed(17, "Kyur4 the Ich (Reanimation version)", 151_574),
];

// The scene release's files `(number, file name, title tag, length in ms)`:
// the 14 the library holds at their measured lengths, and below them the
// three `Rmx` files, each 50 ms longer than its track.
const PROJECT_REVOLUTION_HELD: [(u32, &str, &str, u64); 14] = [
    (
        1,
        "01-linkin_park-cure_for_the_itch",
        "Cure For The Itch",
        156_839,
    ),
    (3, "03-linkin_park-mike", "Mike", 6_060),
    (
        4,
        "04-linkin_park-hit_the_floor_(noise_instrumental_project)",
        "Hit The Floor (Noise Instrumental Project)",
        169_169,
    ),
    (
        6,
        "06-linkin_park-giving_in_(feat._adema)",
        "Giving In (Feat. Adema)",
        236_983,
    ),
    (
        7,
        "07-linkin_park-a_place_for_my_head_(long_down_vocal_instrumental_mix_project)",
        "A Place For My Head (Long Down Vocal Instrumental Mix Project)",
        224_888,
    ),
    (
        8,
        "08-linkin_park-my_december_(down_mix_instrumental_project)",
        "My December (Down Mix Instrumental Project)",
        196_075,
    ),
    (9, "09-linkin_park-session.wav", "Session.Wav", 143_961),
    (
        10,
        "10-linkin_park-in_the_end_(down_mix_instrumental_project)",
        "In The End (Down Mix Instrumental Project)",
        208_405,
    ),
    (
        11,
        "11-linkin_park-its_going_down_(feat._xecutioers)",
        "It's Going Down (Feat. Xecutioers)",
        244_167,
    ),
    (
        12,
        "12-linkin_park-one_step_closer_(cut_off_instrumental_project)",
        "One Step Closer (Cut Off Instrumental Project)",
        246_256,
    ),
    (
        13,
        "13-linkin_park-crawling_(down_beat_instrumental_project)",
        "Crawling (Down Beat Instrumental Project)",
        246_648,
    ),
    (
        14,
        "14-linkin_park-faint_(beat_only_instrumental_project)",
        "Faint (Beat Only Instrumental Project)",
        154_906,
    ),
    (
        15,
        "15-linkin_park-papercut_(rewind_instrumental_project)",
        "Papercut (Rewind Instrumental Project)",
        190_093,
    ),
    (
        17,
        "17-linkin_park-kyur4_the_ich_(reanimation_version)",
        "Kyur4 The Ich (Reanimation Version)",
        152_059,
    ),
];

const PROJECT_REVOLUTION_RMX: [(u32, &str, &str, u64); 3] = [
    (
        2,
        "02-linkin_park-by_myself_(marylin_manson_rmx)",
        "By Myself (Marylin Manson Rmx)",
        264_943,
    ),
    (
        5,
        "05-linkin_park-in_the_end_(club_rmx)",
        "In The End (Club Rmx)",
        479_330,
    ),
    (
        16,
        "16-linkin_park-in_the_end_(techno_rmx)",
        "In The End (Techno Rmx)",
        381_503,
    ),
];

const fn listed(number: u16, title: &'static str, length_ms: i64) -> ListedTrack {
    ListedTrack {
        disc: 1,
        number,
        title,
        recording: None,
        length_ms,
    }
}

fn write_release_files(dir: &Path, files: &[(u32, &str, &'static str, u64)]) {
    for &(number, name, title, length_ms) in files {
        media_files::write_tagged_flac(
            &dir.join(format!("{name}.flac")),
            Some(Duration::from_millis(length_ms)),
            &AudioTags {
                track: Some(number),
                title: Some(title),
                ..AudioTags::default()
            },
        );
    }
}

async fn seed_project_revolution(storage: &Storage, root: &str) -> (i64, Vec<i64>) {
    let seeded = seed_album(
        storage,
        root,
        ARTIST_MB,
        "Linkin Park",
        "Project Revolution",
        2004,
        &[],
    )
    .await;
    let track_ids = seed_listed_tracks(storage, seeded.album_id, &PROJECT_REVOLUTION_TRACKS).await;
    (seeded.album_id, track_ids)
}

// The release grabbed again for the three tracks its first import left out: its
// lengths agree, so the two `Rmx` remixes land by their titles and the remix
// whose remixer is misspelt by its number.
#[tokio::test]
async fn a_measured_download_lands_its_rmx_remixes_on_their_remix_tracks() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let (album_id, track_ids) =
        seed_project_revolution(&storage, &lib.path().to_string_lossy()).await;
    let (_dl, dir) = release_dir("Linkin_Park-Project_Revolution-2006-ABUSE");
    write_release_files(&dir, &PROJECT_REVOLUTION_HELD);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(album_id),
        grab_id: None,
    };
    let first = FakeDownloadClient::completed("hash-first", "Project Revolution", dir.clone());
    let held = pipeline
        .on_download_complete(&first, "hash-first", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("first import");
    assert_eq!(14, outcome_counts(&held).imported, "{held:?}");
    write_release_files(&dir, &PROJECT_REVOLUTION_RMX);
    let second = FakeDownloadClient::completed("hash-second", "Project Revolution", dir);

    let outcomes = pipeline
        .on_download_complete(
            &second,
            "hash-second",
            &hint,
            Listings::StoredOnly,
            at(6_000),
        )
        .await
        .expect("second import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 3,
                contested: 0,
                unmatched: 0,
                conflict: 0
            },
            14,
            vec![1; 17],
        ),
        (
            outcome_counts(&outcomes),
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, MusicImportOutcome::SkippedIdentical { .. }))
                .count(),
            files_per_track(&storage, &track_ids).await,
        ),
        "the three remixes land beside the 14 files the library holds: {outcomes:?}",
    );
    storage.close().await;
}

// The same three files in a download too small to be measured: the `Rmx`
// remixes agree with their tracks as written, while the misspelt remixer's
// title agrees with none.
#[tokio::test]
async fn an_unmeasured_download_lands_rmx_remixes_by_title_alone() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let (album_id, track_ids) =
        seed_project_revolution(&storage, &lib.path().to_string_lossy()).await;
    let (_dl, dir) = release_dir("Linkin_Park-Project_Revolution-2006-ABUSE");
    write_release_files(&dir, &PROJECT_REVOLUTION_RMX);
    let misspelt = dir.join(format!("{}.flac", PROJECT_REVOLUTION_RMX[0].1));
    let client = FakeDownloadClient::completed("hash-rmx", "Project Revolution", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(&client, "hash-rmx", &hint, Listings::StoredOnly, at(5_000))
        .await
        .expect("import");
    let refusal = pipeline
        .explain_refusal(&misspelt, album_id)
        .await
        .expect("the refusal is explained");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 2,
                contested: 0,
                unmatched: 1,
                conflict: 0
            },
            vec![0, 1, 1],
            (
                RefusalReason::TitleDisagrees,
                Some("By Myself (Marylin Manson Rmx)".to_owned()),
                Some("By Myself (Marilyn Manson remix)".to_owned()),
            ),
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &[track_ids[1], track_ids[4], track_ids[15]]).await,
            (refusal.reason, refusal.tag_title, refusal.slot_title),
        ),
        "only the two titles agreeing as written land: {outcomes:?}",
    );
    storage.close().await;
}

// Two copies of one track in one download whose title agrees once a
// decoration is set aside (a peer's collision rename beside the original) land
// one copy, rather than yielding to each other until nothing lands.
#[tokio::test]
async fn decorated_twins_of_one_track_in_one_download_land_one_copy() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer");
    for name in [
        "01 Airbag (Remastered).flac",
        "01 Airbag (Remastered)_639301855393324857.flac",
    ] {
        write_flac(
            &dir.join(name),
            &AudioTags {
                track: Some(1),
                title: Some("Airbag (Remastered)"),
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-twins", "OK Computer", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-twins",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 1,
                contested: 1,
                unmatched: 0,
                conflict: 0
            },
            vec![1]
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &seeded.track_ids).await,
        ),
        "the two copies are one recording, so one lands and the other yields to it: \
         {outcomes:?}",
    );
    storage.close().await;
}

// Two copies of one track in one download, of one length and with different
// bytes, land one copy and record no import conflict; the other stays in the
// download, which the import never deletes from.
#[tokio::test]
async fn same_length_twins_land_one_and_leave_the_other_in_the_download() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        &[(1, 1, "Airbag")],
    )
    .await;
    let (_dl, dir) = release_dir("OK Computer");
    let twins: Vec<PathBuf> = ["CD", "Web"]
        .iter()
        .map(|folder| dir.join(folder).join("01 Airbag.flac"))
        .collect();
    for (twin, artist) in twins.iter().zip([Some("Radiohead"), None]) {
        media_files::write_tagged_flac(
            twin,
            Some(Duration::from_secs(200)),
            &AudioTags {
                track: Some(1),
                title: Some("Airbag"),
                artist,
                ..AudioTags::default()
            },
        );
    }
    let client = FakeDownloadClient::completed("hash-twins", "OK Computer", dir);
    let (bus, _disp) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default());
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = pipeline
        .on_download_complete(
            &client,
            "hash-twins",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    assert_eq!(
        (
            OutcomeCounts {
                imported: 1,
                contested: 1,
                unmatched: 0,
                conflict: 0
            },
            vec![1],
            0,
            vec![true, true],
        ),
        (
            outcome_counts(&outcomes),
            files_per_track(&storage, &seeded.track_ids).await,
            conflict_history_rows(&storage, seeded.track_ids[0]).await,
            twins.iter().map(|twin| twin.exists()).collect::<Vec<_>>(),
        ),
        "the second copy yields to its twin, no conflict is recorded and both stay in the \
         download: {outcomes:?}",
    );
    storage.close().await;
}

// The event an enhancer runs over names only the paths the import landed, so
// their common folder is the album's, never the replaced file's.
#[tokio::test]
async fn a_replaced_event_lists_landed_paths_only() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let seeded = seed_album(
        &storage,
        &root,
        ARTIST_MB,
        "Radiohead",
        "OK Computer",
        1997,
        AIRBAG_AND_PARANOID,
    )
    .await;
    rank_mp3_after_flac(&storage, seeded.artist_id).await;
    let home = format!("{root}/Radiohead/OK Computer");
    let kept = format!("{home}/02 Paranoid Android.flac");
    write_flac(
        Path::new(&kept),
        &AudioTags {
            track: Some(2),
            title: Some("Paranoid Android"),
            ..AudioTags::default()
        },
    );
    record_held(&storage, seeded.track_ids[1], &kept, QualityTier::Flac).await;
    let held = format!("{root}/Radiohead/OK Computer (MP3)/01 Airbag.mp3");
    // Both copies as long as the track, so the download's claims it.
    media_files::write_tagged(
        Path::new(&held),
        &media_files::mp3(Duration::from_secs(200), 320, 0).expect("an MP3 stream"),
        TagType::Id3v2,
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            ..AudioTags::default()
        },
    );
    record_held(&storage, seeded.track_ids[0], &held, QualityTier::Mp3_V0).await;
    let (_dl, dir) = release_dir("OK Computer [FLAC]");
    media_files::write_tagged_flac(
        &dir.join("01 Airbag.flac"),
        Some(Duration::from_secs(200)),
        &AudioTags {
            track: Some(1),
            title: Some("Airbag"),
            ..AudioTags::default()
        },
    );
    let client = FakeDownloadClient::completed("hash-replace", "OK Computer", dir);
    let (server, bus, _disp) = event_capture().await;
    let hint = AlbumMatchHint {
        album_id: Some(seeded.album_id),
        grab_id: None,
    };

    let outcomes = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &client,
            "hash-replace",
            &hint,
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("import");

    let events = collect_events(&server, 1).await;
    let paths: Vec<String> = events
        .iter()
        .filter(|event| event["type"].as_str() == Some(TYPE_IMPORTED))
        .flat_map(|event| {
            event["data"]["tracks"]
                .as_array()
                .expect("tracks")
                .iter()
                .map(|track| track["path"].as_str().expect("a path").to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(
        vec![format!("{home}/01 - Airbag.flac")],
        paths,
        "the one album event names the landed FLAC alone: {outcomes:?}",
    );
    storage.close().await;
}

// The artist's profile ranks the MP3 tiers after FLAC.
async fn rank_mp3_after_flac(storage: &Storage, artist_id: i64) {
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("artist read")
        .expect("the artist");
    let tiers = vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0];
    storage
        .quality_profiles()
        .update(
            artist.quality_profile_id,
            &QualityProfileUpdate {
                profile: QualityProfile {
                    name: "Any".to_owned(),
                    media_type: MediaType::Music,
                    allowed: tiers.iter().copied().collect(),
                    preferred_order: tiers,
                    upgrade_allowed: false,
                    cutoff: QualityTier::Flac,
                    language: ProfileLanguage::Any,
                },
            },
        )
        .await
        .expect("profile update")
        .expect("the profile");
}

async fn record_held(storage: &Storage, track_id: i64, path: &str, quality: QualityTier) {
    let size_bytes = std::fs::metadata(path).expect("the held file").len();
    storage
        .track_files()
        .insert(&track_file(
            track_id,
            path.to_owned(),
            size_bytes,
            Some(quality),
            None,
            at(1),
        ))
        .await
        .expect("record the held file");
}

#[tokio::test]
async fn a_re_walk_that_lands_nothing_new_sends_no_album_event_and_no_library_refresh() {
    use wiremock::matchers::method;

    let TestStorage { storage, dir: _db } = storage().await;
    let staged = staged_one_track_album(&storage, "hash-re-walk").await;
    let plex = MockServer::builder().start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plex)
        .await;
    let notifiers = [common::plex_notifier(&plex, MediaType::Music)];
    let (hooks, bus, _disp) = event_capture().await;
    let pipeline = MusicImportPipeline::new(&storage, &bus, &notifiers, AdoptionLock::default());
    pipeline
        .on_download_complete(
            &staged.client,
            "hash-re-walk",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the first pass imports the album");
    collect_events(&hooks, 1).await;
    let refreshes_after_import = plex
        .received_requests()
        .await
        .expect("request recording is on")
        .len();

    let second = pipeline
        .on_download_complete(
            &staged.client,
            "hash-re-walk",
            &AlbumMatchHint::default(),
            Listings::StoredOnly,
            at(5_015),
        )
        .await
        .expect("the re-walk completes");

    assert!(
        second
            .iter()
            .all(|outcome| matches!(outcome, MusicImportOutcome::SkippedIdentical { .. })),
        "the re-walk lands nothing new: {second:?}",
    );
    let events = settle_events(&hooks, 1).await;
    let refreshes = plex
        .received_requests()
        .await
        .expect("request recording is on")
        .len();
    assert_eq!(
        (1, refreshes_after_import),
        (count_of_type(&events, TYPE_IMPORTED), refreshes),
        "a pass that lands nothing new sends no second album event and no second \
         library refresh: {events:#?}",
    );
    storage.close().await;
}

const FEEL_IT_OUT_SINGLE_RG: &str = "7a44cb00-8637-3545-ac71-627055754c71";

async fn seed_sibling(
    storage: &Storage,
    artist_id: i64,
    mb_id: &str,
    (title, year): (&str, i64),
    release_type: ReleaseType,
    tracks: &[TrackSpec],
) -> SeededAlbum {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(cider_core::MbId::try_from(mb_id).expect("sibling rg")),
            title: title.to_owned(),
            release_type,
            released_at: Some(at(year_to_secs(year))),
            monitored: true,
        })
        .await
        .expect("sibling album");
    let mut track_ids = Vec::with_capacity(tracks.len());
    for &(disc, number, title) in tracks {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: disc,
                track_number: number,
                title: title.to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("sibling track");
        track_ids.push(track.id);
    }
    SeededAlbum {
        artist_id,
        album_id: album.id,
        track_ids,
    }
}

async fn seed_feel_it_out(storage: &Storage, root: &str) -> SeededAlbum {
    seed_album(
        storage,
        root,
        ARTIST_MB,
        "Phuturistix",
        "Feel It Out",
        2003,
        &[(1, 1, "Feel It Out"), (1, 2, "Beautiful")],
    )
    .await
}

async fn seed_feel_it_out_single(storage: &Storage, album: &SeededAlbum) -> SeededAlbum {
    seed_sibling(
        storage,
        album.artist_id,
        FEEL_IT_OUT_SINGLE_RG,
        ("Feel It Out", 2003),
        ReleaseType::Single,
        &[(1, 1, "Feel It Out"), (1, 2, "Feel It Out (Daluq mix)")],
    )
    .await
}

fn tagged_for(release_group: &'static str, track: u32, title: &'static str) -> AudioTags<'static> {
    AudioTags {
        track: Some(track),
        title: Some(title),
        release_group: Some(release_group),
        ..AudioTags::default()
    }
}

async fn land_feel_it_out(
    storage: &Storage,
    album: &SeededAlbum,
    tags: &AudioTags<'_>,
) -> (Vec<MusicImportOutcome>, Vec<String>) {
    let (_dl, dir) = release_dir("Phuturistix - Feel It Out");
    write_flac(&dir.join("01 Feel It Out.flac"), tags);
    let (bus, _disp) = common::quiet_bus();
    let outcomes = import_download(storage, &bus, album.album_id, dir).await;
    let recorded = track_files::recorded(storage, album.track_ids[0]).await;
    (outcomes, recorded)
}

#[tokio::test]
async fn an_album_sharing_its_title_and_year_with_another_type_lands_in_a_folder_of_its_type() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let album = seed_feel_it_out(&storage, &root).await;
    seed_feel_it_out_single(&storage, &album).await;

    let (outcomes, recorded) =
        land_feel_it_out(&storage, &album, &album_tags(1, "Feel It Out")).await;

    assert_eq!(
        (
            vec![Some(album.track_ids[0])],
            vec![format!(
                "{root}/Phuturistix/Feel It Out (2003) [Album]/01 - Feel It Out.flac"
            )],
        ),
        (landed_tracks(&outcomes), recorded),
        "{outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_no_other_album_of_its_artist_shares_a_name_with_keeps_title_and_year() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let album = seed_feel_it_out(&storage, &root).await;
    seed_sibling(
        &storage,
        album.artist_id,
        FEEL_IT_OUT_SINGLE_RG,
        ("Beautiful", 2003),
        ReleaseType::Single,
        &[(1, 1, "Beautiful")],
    )
    .await;

    let (outcomes, recorded) =
        land_feel_it_out(&storage, &album, &album_tags(1, "Feel It Out")).await;

    assert_eq!(
        vec![format!(
            "{root}/Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"
        )],
        recorded,
        "{outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_sharing_its_title_year_and_type_lands_in_a_folder_of_its_release_group() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let album = seed_feel_it_out(&storage, &root).await;
    seed_sibling(
        &storage,
        album.artist_id,
        "e31ed653-672c-4432-91e8-4565a6202fc8",
        ("Feel It Out", 2003),
        ReleaseType::Album,
        &[(1, 1, "Feel It Out")],
    )
    .await;

    let (outcomes, recorded) =
        land_feel_it_out(&storage, &album, &album_tags(1, "Feel It Out")).await;

    assert_eq!(
        vec![format!(
            "{root}/Phuturistix/Feel It Out (2003) [Album f22942a1]/01 - Feel It Out.flac"
        )],
        recorded,
        "{outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_single_named_like_its_album_lands_beside_it_instead_of_on_its_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let album = seed_feel_it_out(&storage, &root).await;
    let held = lib
        .path()
        .join("Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac");
    record_on_disk(
        &storage,
        album.track_ids[0],
        &held,
        None,
        &album_tags(1, "Feel It Out"),
    )
    .await;
    let single = seed_feel_it_out_single(&storage, &album).await;

    let (outcomes, recorded) = land_feel_it_out(
        &storage,
        &single,
        &tagged_for(FEEL_IT_OUT_SINGLE_RG, 1, "Feel It Out"),
    )
    .await;

    assert_eq!(
        (
            vec![Some(single.track_ids[0])],
            vec![format!(
                "{root}/Phuturistix/Feel It Out (2003) [Single]/01 - Feel It Out.flac"
            )],
            vec![held.display().to_string()],
        ),
        (
            landed_tracks(&outcomes),
            recorded,
            track_files::recorded(&storage, album.track_ids[0]).await,
        ),
        "{outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_holding_files_keeps_landing_in_its_folder_once_a_sibling_shares_its_name() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let root = lib.path().to_string_lossy().into_owned();
    let album = seed_feel_it_out(&storage, &root).await;
    record_on_disk(
        &storage,
        album.track_ids[1],
        &lib.path()
            .join("Phuturistix/Feel It Out (2003)/02 - Beautiful.flac"),
        None,
        &album_tags(2, "Beautiful"),
    )
    .await;
    seed_feel_it_out_single(&storage, &album).await;

    let (outcomes, recorded) =
        land_feel_it_out(&storage, &album, &album_tags(1, "Feel It Out")).await;

    assert_eq!(
        vec![format!(
            "{root}/Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"
        )],
        recorded,
        "{outcomes:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_rescan_of_an_album_with_no_file_reads_its_marked_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let lib = TempDir::new().expect("library dir");
    let album = seed_feel_it_out(&storage, &lib.path().to_string_lossy()).await;
    record_on_disk(
        &storage,
        album.track_ids[0],
        &lib.path()
            .join("Phuturistix/Feel It Out (2003)/01 - Feel It Out.flac"),
        None,
        &album_tags(1, "Feel It Out"),
    )
    .await;
    let single = seed_feel_it_out_single(&storage, &album).await;
    let marked = lib
        .path()
        .join("Phuturistix/Feel It Out (2003) [Single]/01 - Feel It Out.flac");
    write_flac(
        &marked,
        &tagged_for(FEEL_IT_OUT_SINGLE_RG, 1, "Feel It Out"),
    );

    let rescanned = cider_import::rescan_album(&storage, single.album_id, at(10)).await;

    assert_eq!(
        vec![marked.display().to_string()],
        track_files::recorded(&storage, single.track_ids[0]).await,
        "{rescanned:?}",
    );
    storage.close().await;
}
