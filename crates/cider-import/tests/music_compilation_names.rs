// Every path that names a compilation's song takes the artist MusicBrainz credits it to, against a real `Storage` and real files on disk.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use cider_core::{
    Album, Artist, GrabStatus, GrabTargetKind, MediaType, QualityTier, ReleaseType, Track,
    VARIOUS_ARTISTS_MBID,
};
use cider_import::AdoptionLock;
use cider_import::music::rejudge::{self, RejudgeSources};
use cider_import::music::{
    self, AlbumMatchHint, CopyNames, CoveredTrack, FileMapping, ItemHint, Listings,
    MusicImportPipeline, NameRule, WorkMerge,
};
use cider_storage::test_util::{TestStorage, at, new_grab, quality_profile, storage};
use cider_storage::{GrabTarget, NewGrab, NewTrackFile, OneWorkPair, Storage};
use cider_test_support::media_files::{self, AudioTags};
use cider_test_support::{FakeDownloadClient, FakeMusicMetadataProvider};
use lofty::file::TaggedFileExt as _;
use lofty::prelude::Accessor as _;
use lofty::tag::TagType;
use tempfile::TempDir;

use self::common::music::{
    AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec, seed_album,
    seed_artist,
};
use self::common::track_files::{record, recorded};

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const NOBODY: &str = "Various Artists";
const CREDIT: &str = "Thom Yorke feat. Björk";
const TITLE: &str = "Late Night Tales";
const RADIOHEAD_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const RELEASE_GROUP: &str = "3c4d5e6f-7a8b-4c3d-9e4f-5a6b7c8d9e0f";
const OTHER_GROUP: &str = "4d5e6f7a-8b9c-4d4e-8f5a-6b7c8d9e0f1a";
const RECORDINGS: [&str; 3] = [
    "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f",
    "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d",
    "2b3c4d5e-6f7a-4b2c-8d3e-4f5a6b7c8d9e",
];
const LENGTH_MS: u64 = 200_000;
const HANDLE: &str = "hash-compilation";

struct Library {
    storage: Storage,
    root: TempDir,
    artist: Artist,
    album: Album,
    tracks: Vec<Track>,
    _db: TempDir,
}

impl Library {
    // An album of `titles` by the artist `mb_id` names, none of whose tracks stores a credit.
    async fn by(mb_id: &str, name: &str, titles: &[&str]) -> Self {
        let TestStorage { storage, dir: db } = storage().await;
        let root = TempDir::new().expect("library root");
        let artist_id = seed_artist(
            &storage,
            ArtistSpec {
                root: root.path(),
                profile: Profile::Own(quality_profile(
                    "Any",
                    MediaType::Music,
                    &[QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
                    QualityTier::Flac,
                )),
                metadata: MetadataProfile::FirstListed,
                name,
                sort_name: name,
                mb_id: Some(mb_id),
            },
        )
        .await;
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the artist reads")
            .expect("the artist");
        let SeededAlbum { album, tracks } =
            add_album(&storage, artist_id, RELEASE_GROUP, titles).await;
        Self {
            storage,
            root,
            artist,
            album,
            tracks,
            _db: db,
        }
    }

    async fn compilation(titles: &[&str]) -> Self {
        Self::by(VARIOUS_ARTISTS_MBID, NOBODY, titles).await
    }

    fn folder(&self) -> PathBuf {
        self.root.path().join("Compilations").join(TITLE)
    }

    async fn credit(&self, track: usize, credit: &str) {
        credit_track(&self.storage, &self.tracks[track], credit).await;
    }

    async fn names(&self) -> Vec<Vec<String>> {
        let mut names = Vec::new();
        for track in &self.tracks {
            names.push(
                recorded(&self.storage, track.id)
                    .await
                    .iter()
                    .map(|path| name_of(path))
                    .collect(),
            );
        }
        names
    }

    async fn grab(&self) -> i64 {
        self.storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(HANDLE.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: self.album.id,
                }),
                status: GrabStatus::Imported,
                ..new_grab("release", TITLE, 1_000)
            })
            .await
            .expect("the grab")
            .id
    }
}

async fn add_album(
    storage: &Storage,
    artist_id: i64,
    release_group: &str,
    titles: &[&str],
) -> SeededAlbum {
    let tracks: Vec<TrackSpec<'_>> = (1..)
        .zip(titles)
        .zip(RECORDINGS)
        .map(|((number, title), recording)| TrackSpec {
            disc: 1,
            number,
            title,
            length_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
            recording: Some(recording),
        })
        .collect();
    seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: TITLE,
            mb_id: Some(release_group),
            release_type: ReleaseType::Compilation,
            released_at: None,
            monitored: true,
            tracks: &tracks,
        },
    )
    .await
}

async fn credit_track(storage: &Storage, track: &Track, credit: &str) {
    storage
        .tracks()
        .fill_artist_credits(
            track.album_id,
            &HashMap::from([(track.id, credit.to_owned())]),
        )
        .await
        .expect("the credit is stored");
}

fn name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .expect("a file name")
        .to_string_lossy()
        .into_owned()
}

fn artist_tag(path: &Path) -> Option<String> {
    lofty::read_from_path(path)
        .expect("the file reads")
        .primary_tag()
        .and_then(|tag| tag.artist().map(std::borrow::Cow::into_owned))
}

fn tags<'tags>(track: &'tags Track, artist: Option<&'tags str>) -> AudioTags<'tags> {
    AudioTags {
        track: Some(u32::from(track.track_number)),
        title: Some(&track.title),
        artist,
        album: Some(TITLE),
        album_artist: Some(NOBODY),
        recording: track.mb_id.as_ref().map(cider_core::MbId::as_str),
        ..AudioTags::default()
    }
}

fn flac(path: &Path, track: &Track, artist: Option<&str>) {
    flac_lasting(path, track, artist, LENGTH_MS);
}

fn flac_lasting(path: &Path, track: &Track, artist: Option<&str>, length_ms: u64) {
    media_files::write_tagged(
        path,
        &media_files::flac(Duration::from_millis(length_ms), 16, 44_100).expect("a FLAC stream"),
        TagType::VorbisComments,
        &tags(track, artist),
    );
}

fn mp3(path: &Path, track: &Track, artist: Option<&str>) {
    media_files::write_tagged(
        path,
        &media_files::mp3(Duration::from_millis(LENGTH_MS), 320, 0).expect("an MP3 stream"),
        TagType::Id3v2,
        &tags(track, artist),
    );
}

struct Download {
    dir: TempDir,
    client: FakeDownloadClient,
}

impl Download {
    fn new() -> Self {
        let dir = TempDir::new().expect("download dir");
        let client =
            FakeDownloadClient::completed(HANDLE, "the release", dir.path().join("release"));
        client.set_default_save_path(dir.path().to_path_buf());
        Self { dir, client }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("release").join(name)
    }
}

async fn import(library: &Library, download: &Download) {
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(&library.storage, &bus, &[], AdoptionLock::default())
        .on_download_complete(
            &download.client,
            HANDLE,
            &AlbumMatchHint {
                album_id: Some(library.album.id),
                grab_id: None,
            },
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import runs");
}

fn named(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

#[tokio::test]
async fn a_download_s_songs_take_the_credit_on_record_else_their_own_tag_s_artist() {
    let library = Library::compilation(&["Airbag", "Lucky", "Lull"]).await;
    library.credit(0, CREDIT).await;
    let download = Download::new();
    for (track, artist) in library.tracks.iter().zip([Some(NOBODY), Some("Low"), None]) {
        flac(
            &download.file(&format!("{}.flac", track.title)),
            track,
            artist,
        );
    }

    import(&library, &download).await;

    assert_eq!(
        (
            vec![
                named("01 - Thom Yorke feat. Björk - Airbag.flac"),
                named("02 - Low - Lucky.flac"),
                named("03 - Various Artists - Lull.flac"),
            ],
            Some(NOBODY.to_owned()),
        ),
        (
            library.names().await,
            artist_tag(
                &library
                    .folder()
                    .join("01 - Thom Yorke feat. Björk - Airbag.flac")
            ),
        ),
        "the credited song is named by its credit and keeps its own artist tag; without a \
         credit the tag's artist names the song, and without either the album's",
    );
}

#[tokio::test]
async fn an_artist_s_own_album_never_carries_a_credit_in_its_names() {
    let library = Library::by(RADIOHEAD_MB, "Radiohead", &["Airbag"]).await;
    library.credit(0, CREDIT).await;
    let download = Download::new();
    flac(
        &download.file("Airbag.flac"),
        &library.tracks[0],
        Some("Radiohead"),
    );

    import(&library, &download).await;

    assert_eq!(vec![named("01 - Airbag.flac")], library.names().await);
}

#[tokio::test]
async fn a_single_song_s_download_takes_the_credit_on_record() {
    let library = Library::compilation(&["Airbag"]).await;
    library.credit(0, CREDIT).await;
    let download = Download::new();
    flac(
        &download.file("05 Airbag.flac"),
        &library.tracks[0],
        Some(NOBODY),
    );
    let (bus, _dispatch) = common::quiet_bus();

    MusicImportPipeline::new(&library.storage, &bus, &[], AdoptionLock::default())
        .on_item_download_complete(
            &download.client,
            HANDLE,
            &ItemHint {
                album_id: library.album.id,
                grab_id: library.grab().await,
                covered: vec![CoveredTrack {
                    track_id: library.tracks[0].id,
                    file: "05 Airbag.flac".to_owned(),
                }],
            },
            Listings::StoredOnly,
            at(5_000),
        )
        .await
        .expect("the import runs");

    assert_eq!(
        vec![named("01 - Thom Yorke feat. Björk - Airbag.flac")],
        library.names().await,
    );
}

#[tokio::test]
async fn a_song_imported_by_hand_takes_the_credit_on_record() {
    let library = Library::compilation(&["Airbag"]).await;
    library.credit(0, CREDIT).await;
    let download = Download::new();
    flac(
        &download.file("Airbag.flac"),
        &library.tracks[0],
        Some(NOBODY),
    );
    let (bus, _dispatch) = common::quiet_bus();
    let pipeline = MusicImportPipeline::new(&library.storage, &bus, &[], AdoptionLock::default());
    let listed = pipeline
        .download_files(&download.client, HANDLE, library.album.id)
        .await
        .expect("the download lists its file");

    pipeline
        .import_mapped(
            &download.client,
            HANDLE,
            library.album.id,
            None,
            &[FileMapping {
                index: listed[0].index,
                token: listed[0].token.clone(),
                track_id: library.tracks[0].id,
            }],
            at(5_000),
        )
        .await
        .expect("the import runs");

    assert_eq!(
        vec![named("01 - Thom Yorke feat. Björk - Airbag.flac")],
        library.names().await,
    );
}

#[tokio::test]
async fn a_better_copy_takes_the_credit_on_record_and_keeps_its_own_artist_tag() {
    let library = Library::compilation(&["Airbag"]).await;
    library.credit(0, CREDIT).await;
    let held = library.folder().join("01 - Various Artists - Airbag.mp3");
    mp3(&held, &library.tracks[0], Some(NOBODY));
    record(
        &library.storage,
        library.tracks[0].id,
        &held,
        QualityTier::Mp3_320,
    )
    .await;
    let download = Download::new();
    flac(
        &download.file("Airbag.flac"),
        &library.tracks[0],
        Some(NOBODY),
    );

    import(&library, &download).await;

    assert_eq!(
        (
            vec![named("01 - Thom Yorke feat. Björk - Airbag.flac")],
            Some(NOBODY.to_owned()),
            false,
        ),
        (
            library.names().await,
            artist_tag(
                &library
                    .folder()
                    .join("01 - Thom Yorke feat. Björk - Airbag.flac")
            ),
            held.exists(),
        ),
        "the copy replaces the MP3 under the credited name, its artist tag as it was",
    );
}

#[tokio::test]
async fn a_file_a_rescan_keeps_against_its_copy_takes_the_credit_on_record() {
    let library = Library::compilation(&["Airbag"]).await;
    library.credit(0, CREDIT).await;
    let held = library.folder().join("01 - Various Artists - Airbag.flac");
    let copy = library.folder().join("01 Airbag copy.flac");
    for path in [&held, &copy] {
        flac(path, &library.tracks[0], Some(NOBODY));
    }
    record(
        &library.storage,
        library.tracks[0].id,
        &held,
        QualityTier::Flac,
    )
    .await;

    cider_import::rescan_album(&library.storage, library.album.id, at(6_000))
        .await
        .expect("the rescan runs");

    assert_eq!(
        (
            vec![named("01 - Thom Yorke feat. Björk - Airbag.flac")],
            false,
            false
        ),
        (library.names().await, held.exists(), copy.exists()),
        "the copy goes and the kept file takes the credited name",
    );
}

#[tokio::test]
async fn re_judged_files_that_trade_tracks_take_the_credits_of_the_tracks_they_take() {
    let library = Library::compilation(&["Airbag", "Lucky"]).await;
    library.credit(0, CREDIT).await;
    library.credit(1, "Low").await;
    let lengths = [300_000_i64, 279_000];
    for (track, length_ms) in library.tracks.iter().zip(lengths) {
        sqlx::query("UPDATE tracks SET duration_ms = ?1, mb_id = NULL WHERE id = ?2")
            .bind(length_ms)
            .bind(track.id)
            .execute(library.storage.pool().write())
            .await
            .expect("the track takes its length");
    }
    let grab_id = library.grab().await;
    for (track, length_ms) in library.tracks.iter().zip([279_200, 300_500]) {
        let path = library.folder().join(format!(
            "{:02} - {NOBODY} - {}.flac",
            track.track_number, track.title
        ));
        let unlinked = Track {
            mb_id: None,
            ..track.clone()
        };
        flac_lasting(&path, &unlinked, Some(NOBODY), length_ms);
        library
            .storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track.id,
                path: path.display().to_string(),
                size_bytes: std::fs::metadata(&path).expect("stat").len(),
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(100),
                grab_id: Some(grab_id),
            })
            .await
            .expect("the file is recorded");
    }
    let stopping = AtomicBool::new(false);
    let listings = FakeMusicMetadataProvider::new().with_release_group_listings(
        library.album.mb_id.as_ref().expect("a release group"),
        Vec::new(),
    );

    let done = rejudge::run(
        &RejudgeSources {
            storage: &library.storage,
            listings: &listings,
            fingerprints: None,
            stopping: &stopping,
        },
        &AdoptionLock::default(),
        &[],
        at(9_000),
    )
    .await;

    assert_eq!(
        (
            2,
            vec![
                named("01 - Thom Yorke feat. Björk - Airbag.flac"),
                named("02 - Low - Lucky.flac"),
            ],
        ),
        (done.moved, library.names().await),
        "each file takes the credited name of the track its length is",
    );
}

#[tokio::test]
async fn a_merged_album_s_file_takes_the_credit_of_the_kept_album_s_track() {
    let library = Library::compilation(&["Airbag", "Lucky"]).await;
    library.credit(1, CREDIT).await;
    let other = add_album(
        &library.storage,
        library.artist.id,
        OTHER_GROUP,
        &["Airbag", "Lucky"],
    )
    .await;
    let kept = library.folder().join("01 - Low - Airbag.flac");
    let moved = library
        .root
        .path()
        .join("Compilations/Another Name")
        .join("02 - Various Artists - Lucky.flac");
    for (path, track) in [(&kept, &library.tracks[0]), (&moved, &other.tracks[1])] {
        flac(path, track, Some(NOBODY));
        record(&library.storage, track.id, path, QualityTier::Flac).await;
    }

    let merge = music::merge_one_work(
        &library.storage,
        OneWorkPair {
            lower: library.album.id,
            higher: other.album.id,
        },
        at(5_000),
    )
    .await
    .expect("the merge runs");

    assert_eq!(
        (
            true,
            vec![
                named("01 - Low - Airbag.flac"),
                named("02 - Thom Yorke feat. Björk - Lucky.flac"),
            ],
        ),
        (
            matches!(merge, WorkMerge::Merged { .. }),
            library.names().await,
        ),
        "the file that joins the kept album takes its track's credited name",
    );
}

#[tokio::test]
async fn only_the_credited_name_is_a_credited_track_s_name() {
    let library = Library::compilation(&["Airbag"]).await;
    let other = library.folder().join("01 - Low - Airbag.flac");
    let credited = library
        .folder()
        .join("01 - Thom Yorke feat. Björk - Airbag.flac");
    flac(&other, &library.tracks[0], Some(NOBODY));
    let mut held = Vec::new();
    for step in ["no credit", "credited", "its name taken"] {
        match step {
            "credited" => library.credit(0, CREDIT).await,
            "its name taken" => flac(&credited, &library.tracks[0], Some(NOBODY)),
            _ => {}
        }
        for rule in [NameRule::Item, NameRule::Album] {
            held.push(
                CopyNames::read(&library.storage, &library.album, &library.artist, rule)
                    .await
                    .expect("the names read")
                    .holder(&library.tracks[0], "flac")
                    .await
                    .expect("the folder reads"),
            );
        }
    }

    assert_eq!(
        vec![
            Some(other.clone()),
            Some(other),
            None,
            None,
            Some(credited.clone()),
            Some(credited),
        ],
        held,
        "a file crediting any artist holds an uncredited track's name; a credited track's \
         import lands at its credited name alone, so only a file there holds it",
    );
}
