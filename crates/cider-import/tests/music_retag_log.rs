// The tests share this binary's one `LogCapture`: their lines are told apart by the path of each test's own file.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::time::Duration;

use cider_common::log_capture::LogCapture;
use cider_core::{MediaType, QualityProfile, QualityTier, ReleaseType};
use cider_import::AdoptionLock;
use cider_import::music::{CoveredTrack, ItemHint, Listings, MusicImportPipeline};
use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::media_files::{self, AudioTags};
use lofty::tag::TagType;
use tempfile::TempDir;

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec,
};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const LENGTH: Duration = Duration::from_secs(200);
const HANDLE: &str = "slsk://peer/OK Computer";
// An ID3v2.4 tag of a title and a date holding the year twice, which lofty's default read refuses.
const TWO_YEARS: &[u8] = b"ID3\x04\0\0\0\0\0\x24\
    TIT2\0\0\0\x06\0\0\x03Lucky\
    TDRC\0\0\0\x0a\0\0\x032019\x002019";

async fn one_song_album(storage: &Storage, root: &Path, title: &str) -> SeededAlbum {
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root,
            profile: Profile::Own(QualityProfile {
                upgrade_allowed: false,
                ..quality_profile(
                    "Any",
                    MediaType::Music,
                    &[QualityTier::Flac, QualityTier::Mp3_320],
                    QualityTier::Flac,
                )
            }),
            metadata: MetadataProfile::FirstListed,
            name: "Radiohead",
            sort_name: "Radiohead",
            mb_id: None,
        },
    )
    .await;
    music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: "OK Computer",
            mb_id: None,
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            tracks: &[TrackSpec {
                disc: 1,
                number: 1,
                title,
                length_ms: Some(i64::try_from(LENGTH.as_millis()).expect("fits")),
                recording: None,
            }],
        },
    )
    .await
}

#[tokio::test]
async fn an_item_whose_retag_is_refused_logs_the_tag_reader_s_own_reason() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let library = one_song_album(&storage, root.path(), "Lucky").await;
    let download = TempDir::new().expect("download folder");
    let source = download.path().join("06 Lucky.mp3");
    let stream = media_files::mp3(LENGTH, 320, 0).expect("an MP3 stream");
    std::fs::write(&source, [TWO_YEARS, &stream].concat()).expect("write the download");
    let client =
        FakeDownloadClient::completed(HANDLE, "OK Computer", download.path().to_path_buf());
    let (bus, _dispatch) = common::quiet_bus();

    MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .on_item_download_complete(
            &client,
            HANDLE,
            &ItemHint {
                album_id: library.album.id,
                grab_id: 1,
                covered: vec![CoveredTrack {
                    track_id: library.tracks[0].id,
                    file: "06 Lucky.mp3".to_owned(),
                }],
            },
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import runs");

    assert!(
        capture.has_line_with(&[
            " WARN ",
            "an item file stays in its download: its retag could not be checked",
            &source.display().to_string(),
            "cause=the file could not be read or written as audio",
            "cause.sources=[Encountered an invalid timestamp",
        ]),
        "the line says why the copy was refused, down to the tag reader's error; log:\n{}",
        capture.text(),
    );
}

#[tokio::test]
async fn a_settled_file_whose_retag_is_refused_logs_why() {
    let capture = LogCapture::ciderd();
    let TestStorage { storage, dir: _db } = storage().await;
    let root = TempDir::new().expect("library root");
    let library = one_song_album(&storage, root.path(), "Airbag").await;
    let artist = root.path().join("Radiohead");
    let tags = AudioTags {
        track: Some(1),
        title: Some("Airbag"),
        album: Some("OK Computer"),
        album_artist: Some("Radiohead"),
        ..AudioTags::default()
    };
    let held = artist.join("OK Computer/01 - Airbag.mp3");
    let stream = media_files::mp3(LENGTH, 320, 0).expect("an MP3 stream");
    media_files::write_tagged(&held, &stream, TagType::Id3v2, &tags);
    track_files::record(&storage, library.tracks[0].id, &held, QualityTier::Mp3_320).await;
    let better = artist.join("OK Computer [FLAC]/01 Airbag.flac");
    media_files::write_tagged_flac(&better, Some(LENGTH), &tags);
    // More metadata blocks than the audio check walks, so it refuses the retag.
    let mut bytes = std::fs::read(&better).expect("read the copy");
    bytes.splice(42..42, [1_u8, 0, 0, 0].repeat(1_100));
    std::fs::write(&better, bytes).expect("pad the copy");
    let (bus, _dispatch) = common::quiet_bus();

    MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
        .adopt_album_in_place(&library.album, std::slice::from_ref(&better), at(5_000))
        .await
        .expect("adopt in place");

    assert!(
        capture.has_line_with(&[
            " WARN ",
            "a settled file stays where it is: it could not be placed",
            &better.display().to_string(),
            "cause=the tag write changed the audio",
        ]),
        "the line says why the copy was refused; log:\n{}",
        capture.text(),
    );
}
