#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    Album, GrabStatus, GrabTargetKind, MediaType, QualityProfile, QualityTier, ReleaseType,
    VARIOUS_ARTISTS_MBID,
};
use cider_import::music::{
    AlbumMatchHint, CopyNames, CoveredTrack, ItemHint, Listings, MusicImportOutcome,
    MusicImportPipeline, NameRule,
};
use cider_import::{AdoptionLock, ImportError};
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewAlbum, NewGrab, NewGrabTrack, NewTrack, Storage};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::{FakeDownloadClient, FakeFailure, FakeMusicMetadataProvider, media_files};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile as _, TaggedFileExt as _};
use lofty::flac::FlacFile;
use lofty::id3::v2::Id3v2Tag;
use lofty::ogg::VorbisComments;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use self::common::music::{self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, TrackSpec};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const AIRBAG: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
const PARANOID: &str = "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d";
const LULL: &str = "2b3c4d5e-6f7a-4b2c-8d3e-4f5a6b7c8d9e";
const COMPILATION_RG: &str = "3c4d5e6f-7a8b-4c3d-9e4f-5a6b7c8d9e0f";
const COMPILATION_RELEASE: &str = "4d5e6f7a-8b9c-4d4e-8f5a-6b7c8d9e0f1a";
const COMPILATION_TRACK: &str = "5e6f7a8b-9c0d-4e5f-9a6b-7c8d9e0f1a2b";
const LENGTH_MS: u64 = 200_000;
const DOWNLOAD: &str = "slsk://peer/Late Night Tales";
const FOLDER: &str = "Late Night Tales";
const ONE_FILE_JOB: &str = "SABnzbd_nzo_item";

struct Library {
    root: TempDir,
    album: Album,
    airbag: i64,
    paranoid: i64,
    lull: i64,
}

impl Library {
    fn home(&self, name: &str) -> PathBuf {
        self.root.path().join("Radiohead/OK Computer").join(name)
    }
}

async fn library(storage: &Storage) -> Library {
    library_by(storage, ARTIST_MB, "Radiohead").await
}

async fn library_by(storage: &Storage, artist_mb: &str, artist_name: &str) -> Library {
    let root = TempDir::new().expect("library root");
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Own(QualityProfile {
                upgrade_allowed: false,
                ..quality_profile(
                    "Any",
                    MediaType::Music,
                    &[QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
                    QualityTier::Flac,
                )
            }),
            metadata: MetadataProfile::FirstListed,
            name: artist_name,
            sort_name: artist_name,
            mb_id: Some(artist_mb),
        },
    )
    .await;
    let length = Some(i64::try_from(LENGTH_MS).expect("fits"));
    let tracks = [
        (1, "Airbag", AIRBAG, length),
        (2, "Paranoid Android", PARANOID, length),
        (3, "Lull", LULL, None),
    ]
    .map(|(number, title, recording, length_ms)| TrackSpec {
        disc: 1,
        number,
        title,
        length_ms,
        recording: Some(recording),
    });
    let seeded = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: "OK Computer",
            mb_id: Some(ALBUM_RG),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            tracks: &tracks,
        },
    )
    .await;
    let library = Library {
        root,
        album: seeded.album,
        airbag: seeded.tracks[0].id,
        paranoid: seeded.tracks[1].id,
        lull: seeded.tracks[2].id,
    };
    let held = library.home("01 - Airbag.flac");
    flac(&held, &Fixture::album_track(1, "Airbag"));
    track_files::record(storage, library.airbag, &held, QualityTier::Flac).await;
    library
}

fn mbid(raw: &str) -> cider_core::MbId {
    cider_core::MbId::try_from(raw).expect("mbid")
}

#[derive(Clone)]
struct Fixture {
    track: u32,
    title: Option<&'static str>,
    album: &'static str,
    album_artist: &'static str,
    release_group: &'static str,
    recording: Option<&'static str>,
    length_ms: Option<u64>,
    // The compilation's own release ids and flag.
    of_the_compilation: bool,
}

impl Fixture {
    fn album_track(track: u32, title: &'static str) -> Self {
        Self {
            track,
            title: Some(title),
            album: "OK Computer",
            album_artist: "Radiohead",
            release_group: ALBUM_RG,
            recording: None,
            length_ms: Some(LENGTH_MS),
            of_the_compilation: false,
        }
    }

    // Track 5 of a compilation, as a Soulseek folder holds it.
    fn compilation(title: Option<&'static str>, recording: Option<&'static str>) -> Self {
        Self {
            track: 5,
            title,
            album: "Late Night Tales",
            album_artist: "Various Artists",
            release_group: COMPILATION_RG,
            recording,
            length_ms: Some(LENGTH_MS + 1_000),
            of_the_compilation: true,
        }
    }

    fn lasting(self, length_ms: Option<u64>) -> Self {
        Self { length_ms, ..self }
    }
}

fn write(path: &Path, bytes: &[u8], tag_type: TagType, fixture: &Fixture) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    std::fs::write(path, bytes).expect("write the stream");
    let mut tag = Tag::new(tag_type);
    tag.set_track(fixture.track);
    if let Some(title) = fixture.title {
        tag.set_title(title.to_owned());
    }
    tag.set_album(fixture.album.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, fixture.album_artist.to_owned());
    tag.insert_text(
        ItemKey::MusicBrainzReleaseGroupId,
        fixture.release_group.to_owned(),
    );
    if fixture.of_the_compilation {
        tag.insert_text(
            ItemKey::MusicBrainzReleaseId,
            COMPILATION_RELEASE.to_owned(),
        );
        tag.insert_text(ItemKey::MusicBrainzTrackId, COMPILATION_TRACK.to_owned());
        tag.insert_text(ItemKey::FlagCompilation, "1".to_owned());
    }
    match (tag_type, fixture.recording) {
        // An MP3 names its recording in a TXXX frame, which the generic tag
        // does not write.
        (TagType::Id3v2, Some(recording)) => {
            let mut id3 = Id3v2Tag::from(tag);
            id3.insert_user_text("MusicBrainz Recording Id".to_owned(), recording.to_owned());
            id3.save_to_path(path, WriteOptions::default())
                .expect("save the tags");
        }
        (_, recording) => {
            if let Some(recording) = recording {
                tag.insert_text(ItemKey::MusicBrainzRecordingId, recording.to_owned());
            }
            tag.save_to_path(path, WriteOptions::default())
                .expect("save the tags");
        }
    }
}

fn flac(path: &Path, fixture: &Fixture) {
    let length = Duration::from_millis(fixture.length_ms.unwrap_or_default());
    write(
        path,
        &media_files::flac(length, 16, 44_100).expect("a FLAC stream"),
        TagType::VorbisComments,
        fixture,
    );
}

struct ItemDownload {
    dir: TempDir,
    client: FakeDownloadClient,
    hint: ItemHint,
}

impl ItemDownload {
    fn folder(&self) -> PathBuf {
        self.dir.path().join(FOLDER)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder().join(name)
    }
}

async fn item_download(
    storage: &Storage,
    library: &Library,
    track_id: i64,
    file: &str,
) -> ItemDownload {
    item_download_on(storage, library, DOWNLOAD, track_id, file).await
}

async fn item_download_on(
    storage: &Storage,
    library: &Library,
    handle: &str,
    track_id: i64,
    file: &str,
) -> ItemDownload {
    let download = item_grab(storage, library, handle, track_id, file).await;
    std::fs::create_dir_all(download.folder()).expect("mkdir the folder");
    download
        .client
        .add_completed(handle, FOLDER, download.folder());
    download
}

// A one-file job's daemon reports the file itself as the download's content
// path, under whatever name it gave the file.
async fn one_file_download(
    storage: &Storage,
    library: &Library,
    track_id: i64,
    file: &str,
    content: &str,
) -> ItemDownload {
    let download = item_grab(storage, library, ONE_FILE_JOB, track_id, file).await;
    download
        .client
        .add_completed(ONE_FILE_JOB, content, download.dir.path().join(content));
    download
}

async fn item_grab(
    storage: &Storage,
    library: &Library,
    handle: &str,
    track_id: i64,
    file: &str,
) -> ItemDownload {
    let dir = TempDir::new().expect("download dir");
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{handle}"),
            title: "Various Artists - Late Night Tales".to_owned(),
            indexer: None,
            download_client: 1,
            external_id: Some(handle.to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: library.album.id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1_000,
        })
        .await
        .expect("the grab");
    let coverage = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: grab.id,
            track_id,
            file,
        })
        .await
        .expect("the coverage");
    assert_eq!(cider_storage::Coverage::Recorded, coverage);
    ItemDownload {
        dir,
        client: FakeDownloadClient::new(),
        hint: ItemHint {
            album_id: library.album.id,
            grab_id: grab.id,
            covered: vec![CoveredTrack {
                track_id,
                file: file.to_owned(),
            }],
        },
    }
}

async fn import(
    storage: &Storage,
    download: &ItemDownload,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    import_on(storage, download, DOWNLOAD).await
}

async fn import_on(
    storage: &Storage,
    download: &ItemDownload,
    handle: &str,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    import_asking(storage, download, handle, Listings::StoredOnly).await
}

async fn import_asking(
    storage: &Storage,
    download: &ItemDownload,
    handle: &str,
    listings: Listings<'_>,
) -> Result<Vec<MusicImportOutcome>, ImportError> {
    let (bus, _dispatch) = common::quiet_bus();
    MusicImportPipeline::new(storage, &bus, &[], AdoptionLock::default())
        .on_item_download_complete(
            &download.client,
            handle,
            &download.hint,
            listings,
            at(5_000),
        )
        .await
}

async fn recorded(storage: &Storage, track_id: i64) -> Vec<(String, Option<i64>)> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| (file.path, file.grab_id))
        .collect()
}

fn tag_of(path: &Path) -> Tag {
    lofty::read_from_path(path)
        .expect("the file reads")
        .primary_tag()
        .expect("a tag")
        .clone()
}

fn text(tag: &Tag, key: ItemKey) -> Option<String> {
    tag.get_string(key).map(str::to_owned)
}

async fn holder_for(
    storage: &Storage,
    library: &Library,
    track: i64,
    extension: &str,
) -> Option<PathBuf> {
    holder_by(storage, library, track, extension, NameRule::Item).await
}

async fn holder_by(
    storage: &Storage,
    library: &Library,
    track: i64,
    extension: &str,
    rule: NameRule,
) -> Option<PathBuf> {
    let artist = storage
        .artists()
        .by_id(library.album.artist_id)
        .await
        .expect("the artist reads")
        .expect("the artist");
    let track = storage
        .tracks()
        .by_id(track)
        .await
        .expect("the track reads")
        .expect("the track");
    CopyNames::read(storage, &library.album, &artist, rule)
        .await
        .expect("the names read")
        .holder(&track, extension)
        .await
        .expect("the folder reads")
}

#[tokio::test]
async fn a_compilation_track_s_name_is_held_whatever_artist_it_credits() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library_by(&storage, VARIOUS_ARTISTS_MBID, "Various Artists").await;
    let held = library.home("02 - Thom Yorke - Paranoid Android.flac");
    flac(&held, &Fixture::album_track(2, "Paranoid Android"));

    assert_eq!(
        (Some(held), None),
        (
            holder_for(&storage, &library, library.paranoid, "flac").await,
            holder_for(&storage, &library, library.paranoid, "mp3").await,
        ),
        "a readable file named for the track with any artist holds a FLAC copy's name, never \
         an MP3 copy's",
    );
}

#[tokio::test]
async fn a_file_at_the_name_holds_it_while_its_stream_reads_or_a_row_records_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let at_name = library.home("02 - Paranoid Android.flac");
    std::fs::write(&at_name, b"a FLAC download stopped before its stream").expect("write");
    let unrecorded = holder_for(&storage, &library, library.paranoid, "flac").await;
    track_files::record(&storage, library.lull, &at_name, QualityTier::Flac).await;
    let recorded = holder_for(&storage, &library, library.paranoid, "flac").await;
    let lull = library.home("03 - Lull.flac");
    flac(&lull, &Fixture::album_track(3, "Lull"));
    let readable = holder_for(&storage, &library, library.lull, "flac").await;

    assert_eq!(
        (None, Some(at_name), Some(lull)),
        (unrecorded, recorded, readable),
        "an unrecorded unreadable file gives the name up; a recorded one or a readable one \
         holds it",
    );
}

#[tokio::test]
async fn an_album_with_no_file_reads_its_names_in_its_own_marked_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let single = storage
        .albums()
        .create(&NewAlbum {
            artist_id: library.album.artist_id,
            mb_id: Some(mbid("7a44cb00-8637-3545-ac71-627055754c71")),
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Single,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("single");
    let paranoid = storage
        .tracks()
        .create(&NewTrack {
            album_id: single.id,
            mb_id: Some(mbid(PARANOID)),
            disc_number: 1,
            track_number: 2,
            title: "Paranoid Android".to_owned(),
            duration_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
        })
        .await
        .expect("single's track");
    flac(
        &library.home("02 - Paranoid Android.flac"),
        &Fixture::album_track(2, "Paranoid Android"),
    );
    let own = library
        .root
        .path()
        .join("Radiohead/OK Computer [Single]/02 - Paranoid Android.flac");
    flac(&own, &Fixture::album_track(2, "Paranoid Android"));
    let artist = storage
        .artists()
        .by_id(single.artist_id)
        .await
        .expect("the artist reads")
        .expect("the artist");

    let holder = CopyNames::read(&storage, &single, &artist, NameRule::Item)
        .await
        .expect("the names read")
        .holder(&paranoid, "flac")
        .await
        .expect("the folder reads");

    assert_eq!(
        Some(own),
        holder,
        "the single's name is in its own folder, not the album's of its title",
    );
}

#[tokio::test]
async fn the_album_rule_holds_a_name_exactly_when_the_album_import_refuses_it() {
    let mut seen = Vec::new();
    for holder in ["recorded", "readable", "unreadable"] {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage).await;
        let at_name = library.home("02 - Paranoid Android.flac");
        if holder == "unreadable" {
            std::fs::write(&at_name, b"a FLAC download stopped before its stream").expect("write");
        } else {
            flac(
                &at_name,
                &Fixture::album_track(2, "Paranoid Android").lasting(Some(LENGTH_MS + 5_000)),
            );
        }
        if holder == "recorded" {
            track_files::record(&storage, library.lull, &at_name, QualityTier::Flac).await;
        }
        let rule = holder_by(
            &storage,
            &library,
            library.paranoid,
            "flac",
            NameRule::Album,
        )
        .await;
        let dir = TempDir::new().expect("download dir");
        let source = dir
            .path()
            .join("OK Computer")
            .join("02 Paranoid Android.flac");
        flac(&source, &Fixture::album_track(2, "Paranoid Android"));
        let client = FakeDownloadClient::completed(
            "hash-album",
            "OK Computer",
            dir.path().join("OK Computer"),
        );
        let (bus, _dispatch) = common::quiet_bus();
        let outcomes = MusicImportPipeline::new(&storage, &bus, &[], AdoptionLock::default())
            .on_download_complete(
                &client,
                "hash-album",
                &AlbumMatchHint {
                    album_id: Some(library.album.id),
                    grab_id: None,
                },
                Listings::StoredOnly,
                at(5_000),
            )
            .await
            .expect("the import runs");
        seen.push((
            holder,
            rule == Some(at_name.clone()),
            outcomes
                == vec![MusicImportOutcome::Conflict {
                    album_id: library.album.id,
                    source: source.display().to_string(),
                    destination: at_name.display().to_string(),
                }],
        ));
    }

    assert_eq!(
        vec![
            ("recorded", true, true),
            ("readable", true, true),
            ("unreadable", true, true),
        ],
        seen,
        "the album rule names each file as the name's holder, and the album import refuses \
         each name as a conflict",
    );
}

fn unmatched(path: &Path) -> MusicImportOutcome {
    MusicImportOutcome::NoTrackMatch {
        source: path.display().to_string(),
    }
}

fn landed_path(outcomes: &[MusicImportOutcome]) -> PathBuf {
    match outcomes {
        [MusicImportOutcome::Imported { landed, .. }] => PathBuf::from(&landed.path),
        other => panic!("one landed file expected, got {other:?}"),
    }
}

#[tokio::test]
async fn an_item_download_lands_the_wanted_track_from_a_compilation_folder_by_recording_id() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.paranoid, "05 Track 05.flac").await;
    flac(
        &download.file("05 Track 05.flac"),
        &Fixture::compilation(None, Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = library.home("02 - Paranoid Android.flac");
    assert_eq!(
        (
            landed.clone(),
            vec![(landed.display().to_string(), Some(download.hint.grab_id))],
        ),
        (
            landed_path(&outcomes),
            recorded(&storage, library.paranoid).await
        ),
        "a file carrying the track's recording id lands on it, whatever album its tags name \
         and whatever its number, linked to its grab",
    );
}

#[tokio::test]
async fn an_untagged_item_file_lands_by_title_and_length() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), None),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        library.home("02 - Paranoid Android.flac"),
        landed_path(&outcomes),
        "a file with no recording id lands by its title as written and a length within 2 s",
    );
}

#[tokio::test]
async fn an_item_file_whose_title_names_a_guest_lands_and_keeps_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let name = "Paranoid Android (feat. Thom Yorke).flac";
    let download = item_download(&storage, &library, library.paranoid, name).await;
    flac(
        &download.file(name),
        &Fixture::compilation(Some("Paranoid Android (feat. Thom Yorke)"), Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = landed_path(&outcomes);
    let tag = tag_of(&landed);
    assert_eq!(
        (
            library.home("02 - Paranoid Android.flac"),
            Some("Paranoid Android (feat. Thom Yorke)".to_owned()),
            Some(PARANOID.to_owned()),
            Some("OK Computer".to_owned()),
        ),
        (
            landed,
            text(&tag, ItemKey::TrackTitle),
            text(&tag, ItemKey::MusicBrainzRecordingId),
            text(&tag, ItemKey::AlbumTitle),
        ),
    );
}

#[tokio::test]
async fn an_item_file_with_a_harmless_note_lands_by_its_title() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "Paranoid Android [Bandcamp bonus track].flac",
    )
    .await;
    flac(
        &download.file("Paranoid Android [Bandcamp bonus track].flac"),
        &Fixture::compilation(Some("Paranoid Android [Bandcamp bonus track]"), None),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        library.home("02 - Paranoid Android.flac"),
        landed_path(&outcomes),
        "a note naming no version is set aside, as the single-song search sets it aside",
    );
}

#[tokio::test]
async fn an_item_file_whose_title_tag_is_cut_at_thirty_characters_lands_by_its_name() {
    const NAME: &str = "02-radiohead--paranoid_android-grp.flac";
    const CUT: &str = "Paranoid Android (2017 Remaste";
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.paranoid, NAME).await;
    flac(&download.file(NAME), &Fixture::compilation(Some(CUT), None));

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = landed_path(&outcomes);
    assert_eq!(
        (
            30,
            library.home("02 - Paranoid Android.flac"),
            Some("Paranoid Android"),
        ),
        (
            CUT.chars().count(),
            landed.clone(),
            tag_of(&landed).title().as_deref(),
        ),
        "a title tag filling the old 30-character field gives way to the file's name, and \
         the copy is retagged with the track's title",
    );
}

#[tokio::test]
async fn an_item_file_whose_cut_title_names_a_live_version_never_lands_by_its_name() {
    const NAME: &str = "05 Paranoid Android.flac";
    const CUT: &str = "Paranoid Android (Live at Glas";
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.paranoid, NAME).await;
    let file = download.file(NAME);
    flac(
        &file,
        &Fixture::compilation(Some(CUT), None).lasting(Some(LENGTH_MS)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (30, vec![unmatched(&file)], Vec::new()),
        (
            CUT.chars().count(),
            outcomes,
            recorded(&storage, library.paranoid).await
        ),
        "a title tag cut inside a group naming a version the track lacks lands nothing, \
         though the file's name agrees and its length is the track's",
    );
}

#[tokio::test]
async fn an_item_file_two_point_five_seconds_off_does_not_land() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let file = download.file("05 Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android"), None).lasting(Some(LENGTH_MS + 2_500)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&file)], Vec::new()),
        (outcomes, recorded(&storage, library.paranoid).await),
        "a title-claimed file 2.5 s from the track's length lands nothing",
    );
}

// The file runs 202,414 ms against the stored 200,000 ms.
const LISTED_MS: u64 = 202_414;

async fn listed_copy(storage: &Storage, library: &Library) -> (ItemDownload, PathBuf) {
    let download = item_download(storage, library, library.paranoid, "Paranoid Android.flac").await;
    let file = download.file("Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android"), None).lasting(Some(LISTED_MS)),
    );
    (download, file)
}

#[tokio::test]
async fn an_item_file_at_a_length_musicbrainz_lists_for_its_recording_lands() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (download, file) = listed_copy(&storage, &library).await;
    let listings = FakeMusicMetadataProvider::new()
        .with_recording_listed_lengths(&mbid(PARANOID), vec![202_400, 202_440]);

    let stored_only = import(&storage, &download).await.expect("the import");
    let asked = import_asking(&storage, &download, DOWNLOAD, Listings::Ask(&listings))
        .await
        .expect("the import");

    assert_eq!(
        (
            vec![unmatched(&file)],
            library.home("02 - Paranoid Android.flac")
        ),
        (stored_only, landed_path(&asked)),
        "2.4 s off the stored length lands nothing on it alone, and lands once MusicBrainz \
         lists a length of the track's recording within 2 s",
    );
}

#[tokio::test]
async fn an_item_file_waits_while_musicbrainz_does_not_answer() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let (download, _file) = listed_copy(&storage, &library).await;
    let listings = FakeMusicMetadataProvider::new()
        .failing(MusicCall::RecordingListedLengths, FakeFailure::RateLimited);

    let imported = import_asking(&storage, &download, DOWNLOAD, Listings::Ask(&listings)).await;

    assert_eq!(
        (true, Vec::new()),
        (
            matches!(imported, Err(ImportError::Metadata(_))),
            recorded(&storage, library.paranoid).await,
        ),
        "a busy MusicBrainz fails the import with nothing landed, so the download waits: \
         {imported:?}",
    );
}

#[tokio::test]
async fn a_radio_edit_never_lands_on_the_album_version() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let file = download.file("05 Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android (Radio Edit)"), Some(PARANOID))
            .lasting(Some(LENGTH_MS)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&file)], Vec::new()),
        (outcomes, recorded(&storage, library.paranoid).await),
        "a title naming a version the track lacks lands nothing, even with the track's \
         recording id and length",
    );
}

#[tokio::test]
async fn an_item_lands_in_the_album_s_folder_renamed_and_retagged_to_the_album() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = landed_path(&outcomes);
    let tag = tag_of(&landed);
    assert_eq!(
        (
            library.home("02 - Paranoid Android.flac"),
            Some("OK Computer".to_owned()),
            Some("Radiohead".to_owned()),
            Some(2),
            Some(ALBUM_RG.to_owned()),
            Some(PARANOID.to_owned()),
            Some("Paranoid Android".to_owned()),
        ),
        (
            landed,
            text(&tag, ItemKey::AlbumTitle),
            text(&tag, ItemKey::AlbumArtist),
            tag.track(),
            text(&tag, ItemKey::MusicBrainzReleaseGroupId),
            text(&tag, ItemKey::MusicBrainzRecordingId),
            text(&tag, ItemKey::TrackTitle),
        ),
        "the file takes the scheme's name in the album's folder and the album's tags",
    );
}

#[tokio::test]
async fn an_item_lands_without_its_source_release_s_barcode_or_totals() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let file = download.file("05 Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let mut comments = VorbisComments::from(tag_of(&file));
    comments.push("BARCODE".to_owned(), "5056391741133".to_owned());
    comments.push("DISCC".to_owned(), "2".to_owned());
    comments
        .save_to_path(&file, WriteOptions::default())
        .expect("the compilation's barcode and disc count");

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = landed_path(&outcomes);
    assert_eq!(
        (None, None),
        (
            vorbis_comment(&landed, "BARCODE"),
            vorbis_comment(&landed, "DISCC")
        ),
        "the placed item names neither the compilation's barcode nor its disc count",
    );
}

#[tokio::test]
async fn an_item_from_a_seeding_torrent_leaves_the_download_s_bytes_unchanged() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let source = download.file("05 Paranoid Android.flac");
    flac(
        &source,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let before = std::fs::read(&source).expect("the source reads");

    let outcomes = import(&storage, &download).await.expect("the import");

    let landed = landed_path(&outcomes);
    assert_eq!(
        (true, true),
        (
            std::fs::read(&source).expect("the source reads") == before,
            std::fs::metadata(&source).expect("source").ino()
                != std::fs::metadata(&landed).expect("landed").ino(),
        ),
        "the retag writes a private copy: the download keeps its bytes and its inode",
    );
}

#[tokio::test]
async fn a_wav_item_file_is_not_claimed() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.lull, "03 Lull.wav").await;
    let file = download.file("03 Lull.wav");
    write(
        &file,
        &common::wav_bytes(),
        TagType::Id3v2,
        &Fixture::compilation(Some("Lull"), Some(LULL)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&file)], Vec::new()),
        (outcomes, recorded(&storage, library.lull).await),
        "a format the retag cannot write keeps another album's tags, so it is never claimed",
    );
}

fn hires_flac(path: &Path, fixture: &Fixture) {
    let length = Duration::from_millis(fixture.length_ms.unwrap_or_default());
    write(
        path,
        &media_files::flac(length, 24, 96_000).expect("a FLAC stream"),
        TagType::VorbisComments,
        fixture,
    );
}

fn length_ms(path: &Path) -> u128 {
    lofty::read_from_path(path)
        .expect("the file reads")
        .properties()
        .duration()
        .as_millis()
}

#[tokio::test]
async fn the_compilation_s_other_files_are_not_imported() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    flac(
        &download.file("06 Lull.flac"),
        &Fixture::compilation(Some("Lull"), Some(LULL)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (1, Vec::new()),
        (outcomes.len(), recorded(&storage, library.lull).await),
        "only the covered track's selected file is read; the album's other wanted track \
         stays without a file",
    );
}

#[tokio::test]
async fn a_track_with_no_stored_length_needs_the_recording_id() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let by_title = item_download_on(
        &storage,
        &library,
        "slsk://a/Tales",
        library.lull,
        "Lull.flac",
    )
    .await;
    let untagged = by_title.file("Lull.flac");
    flac(&untagged, &Fixture::compilation(Some("Lull"), None));
    let by_id = item_download_on(
        &storage,
        &library,
        "slsk://b/Tales",
        library.lull,
        "Lull.flac",
    )
    .await;
    flac(
        &by_id.file("Lull.flac"),
        &Fixture::compilation(Some("Lull"), Some(LULL)),
    );

    let refused = import_on(&storage, &by_title, "slsk://a/Tales")
        .await
        .expect("the import by title");
    let landed = import_on(&storage, &by_id, "slsk://b/Tales")
        .await
        .expect("the import by recording id");

    assert_eq!(
        (vec![unmatched(&untagged)], library.home("03 - Lull.flac")),
        (refused, landed_path(&landed)),
        "a track with no stored length takes no file by title, and takes one by its \
         recording id",
    );
}

#[tokio::test]
async fn an_item_file_with_the_recording_id_but_another_length_does_not_land() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let file = download.file("05 Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID))
            .lasting(Some(LENGTH_MS + 36_000)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&file)], Vec::new()),
        (outcomes, recorded(&storage, library.paranoid).await),
        "a recording id on a file of another length (another edit) lands nothing",
    );
}

#[tokio::test]
async fn an_item_file_whose_length_cannot_be_read_does_not_land_by_title() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let file = download.file("05 Paranoid Android.flac");
    flac(
        &file,
        &Fixture::compilation(Some("Paranoid Android"), None).lasting(None),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&file)], Vec::new()),
        (outcomes, recorded(&storage, library.paranoid).await),
        "a title claim needs a known file length",
    );
}

#[tokio::test]
async fn an_item_import_reads_only_the_file_its_grab_selected() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.paranoid, "07 Exit Music.flac").await;
    let selected = download.file("07 Exit Music.flac");
    flac(&selected, &Fixture::compilation(Some("Exit Music"), None));
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (vec![unmatched(&selected)], Vec::new()),
        (outcomes, recorded(&storage, library.paranoid).await),
        "a matching file the grab did not select is never read",
    );
}

#[tokio::test]
async fn an_item_import_ignores_a_collision_suffixed_copy_in_the_same_folder() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID))
            .lasting(Some(LENGTH_MS + 1_500)),
    );
    flac(
        &download.file("05 Paranoid Android_639012345678901234.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID))
            .lasting(Some(LENGTH_MS - 500)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        u128::from(LENGTH_MS + 1_500),
        length_ms(&landed_path(&outcomes)),
        "the selected file lands, never the other peer's copy slskd wrote beside it",
    );
}

#[tokio::test]
async fn an_item_retag_drops_the_source_release_ids_when_the_album_has_none() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let tag = tag_of(&landed_path(&outcomes));
    assert_eq!(
        (None, None),
        (
            text(&tag, ItemKey::MusicBrainzReleaseId),
            text(&tag, ItemKey::MusicBrainzTrackId),
        ),
        "the compilation's release and release track ids go, as the album names no release",
    );
}

#[tokio::test]
async fn an_item_retag_clears_the_compilation_flag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let flac_download = item_download_on(
        &storage,
        &library,
        "slsk://a/Tales",
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &flac_download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let mp3_download = item_download_on(
        &storage,
        &library,
        "slsk://b/Tales",
        library.lull,
        "06 Lull.mp3",
    )
    .await;
    write(
        &mp3_download.file("06 Lull.mp3"),
        &media_files::bare_mp3(),
        TagType::Id3v2,
        &Fixture::compilation(Some("Lull"), Some(LULL)),
    );

    let flac_landed = import_on(&storage, &flac_download, "slsk://a/Tales")
        .await
        .expect("the FLAC import");
    let mp3_landed = import_on(&storage, &mp3_download, "slsk://b/Tales")
        .await
        .expect("the MP3 import");

    assert_eq!(
        (None, None),
        (
            text(
                &tag_of(&landed_path(&flac_landed)),
                ItemKey::FlagCompilation
            ),
            text(&tag_of(&landed_path(&mp3_landed)), ItemKey::FlagCompilation),
        ),
        "the compilation flag goes from a FLAC and an MP3 alike",
    );
}

#[tokio::test]
async fn a_title_claimed_item_file_is_retagged_without_a_recording_id() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), None),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let tag = tag_of(&landed_path(&outcomes));
    assert_eq!(
        (None, Some("OK Computer".to_owned())),
        (
            text(&tag, ItemKey::MusicBrainzRecordingId),
            text(&tag, ItemKey::AlbumTitle),
        ),
        "a file claimed by its title and length is not given the track's recording id",
    );
}

#[tokio::test]
async fn a_title_claimed_item_copy_never_replaces_a_held_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(&storage, &library, library.airbag, "01 Airbag.flac").await;
    let better = download.file("01 Airbag.flac");
    hires_flac(
        &better,
        &Fixture::compilation(Some("Airbag"), None).lasting(Some(LENGTH_MS)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    let held = library.home("01 - Airbag.flac");
    assert_eq!(
        (
            vec![MusicImportOutcome::ContestedSlot {
                album_id: library.album.id,
                track_id: library.airbag,
                source: better.display().to_string(),
                duration_ms: Some(i64::try_from(LENGTH_MS).expect("fits")),
                held: true,
            }],
            vec![(held.display().to_string(), None)],
        ),
        (outcomes, recorded(&storage, library.airbag).await),
        "a better copy claimed by its title alone is no strict claim, so the held file stays",
    );
}

#[tokio::test]
async fn a_better_item_copy_replaces_the_held_track_and_a_worse_one_stays() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let held = library.home("01 - Airbag.flac");
    let worse = item_download_on(
        &storage,
        &library,
        "slsk://a/Tales",
        library.airbag,
        "01 Airbag.flac",
    )
    .await;
    write(
        &worse.file("01 Airbag.flac"),
        &media_files::flac(Duration::from_millis(LENGTH_MS), 16, 22_050).expect("a FLAC stream"),
        TagType::VorbisComments,
        &Fixture::compilation(Some("Airbag"), Some(AIRBAG)).lasting(Some(LENGTH_MS)),
    );
    let better = item_download_on(
        &storage,
        &library,
        "slsk://b/Tales",
        library.airbag,
        "01 Airbag.flac",
    )
    .await;
    hires_flac(
        &better.file("01 Airbag.flac"),
        &Fixture::compilation(Some("Airbag"), Some(AIRBAG)).lasting(Some(LENGTH_MS)),
    );

    let kept = import_on(&storage, &worse, "slsk://a/Tales")
        .await
        .expect("the worse import");
    let after_worse = recorded(&storage, library.airbag).await;
    let replaced = import_on(&storage, &better, "slsk://b/Tales")
        .await
        .expect("the better import");

    let bit_depth = lofty::read_from_path(&held)
        .expect("the held name reads")
        .properties()
        .bit_depth();
    assert_eq!(
        (
            true,
            vec![(held.display().to_string(), None)],
            true,
            vec![(held.display().to_string(), Some(better.hint.grab_id))],
            Some(24),
        ),
        (
            matches!(
                kept.as_slice(),
                [MusicImportOutcome::ContestedSlot { held: true, .. }]
            ),
            after_worse,
            matches!(replaced.as_slice(), [MusicImportOutcome::Replaced { .. }]),
            recorded(&storage, library.airbag).await,
            bit_depth,
        ),
        "a worse copy leaves the held file, and a better copy by the recording id takes its \
         place under its name",
    );
}

#[tokio::test]
async fn an_item_retag_writes_a_compilation_album_s_flag() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library_by(&storage, VARIOUS_ARTISTS_MBID, "Various Artists").await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    flac(
        &download.file("05 Paranoid Android.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        Some("1".to_owned()),
        text(&tag_of(&landed_path(&outcomes)), ItemKey::FlagCompilation),
        "a file placed into a compilation album carries the album's compilation flag",
    );
}

#[tokio::test]
async fn an_item_copy_a_stopped_pass_placed_is_recorded_where_it_lies() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let source = download.file("05 Paranoid Android.flac");
    flac(
        &source,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let placed = library.home("02 - Paranoid Android.flac");
    std::fs::copy(&source, &placed).expect("an earlier pass's copy");

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (
            placed.clone(),
            vec![(placed.display().to_string(), Some(download.hint.grab_id))],
        ),
        (
            landed_path(&outcomes),
            recorded(&storage, library.paranoid).await
        ),
        "an unrecorded copy holding the source's audio at the name is recorded in place",
    );
}

#[tokio::test]
async fn an_item_whose_name_another_file_holds_lands_nothing() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = item_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    let source = download.file("05 Paranoid Android.flac");
    flac(
        &source,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let taken = library.home("02 - Paranoid Android.flac");
    hires_flac(&taken, &Fixture::album_track(2, "Paranoid Android"));
    let before = std::fs::read(&taken).expect("the other file reads");

    let outcomes = import(&storage, &download).await.expect("the import");

    assert_eq!(
        (
            vec![MusicImportOutcome::Conflict {
                album_id: library.album.id,
                source: source.display().to_string(),
                destination: taken.display().to_string(),
            }],
            Vec::new(),
            true,
        ),
        (
            outcomes,
            recorded(&storage, library.paranoid).await,
            std::fs::read(&taken).expect("the other file reads") == before,
        ),
        "another file at the name keeps it, and the item lands nothing",
    );
}

#[tokio::test]
async fn an_item_selection_no_file_can_have_reads_as_holding_no_audio() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let overlong = format!("{}.flac", "a".repeat(300));
    let download = item_download(&storage, &library, library.paranoid, &overlong).await;

    let result = import(&storage, &download).await;

    assert!(
        matches!(result, Err(ImportError::NoMediaFile { .. })),
        "a selected name longer than any file name reads as no importable audio, got {result:?}",
    );
}

#[tokio::test]
async fn an_item_selection_outside_the_download_is_never_read() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let outside = TempDir::new().expect("another folder");
    let escaping = item_download(&storage, &library, library.paranoid, "../escape.flac").await;
    flac(
        &escaping.dir.path().join("escape.flac"),
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let absolute_file = outside.path().join("05 Paranoid Android.flac");
    flac(
        &absolute_file,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let absolute = item_download_on(
        &storage,
        &library,
        "slsk://b/Tales",
        library.paranoid,
        &absolute_file.display().to_string(),
    )
    .await;

    let results = [
        import(&storage, &escaping).await,
        import_on(&storage, &absolute, "slsk://b/Tales").await,
    ];

    assert!(
        results
            .iter()
            .all(|result| matches!(result, Err(ImportError::NoMediaFile { .. }))),
        "a selection naming a parent folder or an absolute path is never read: {results:?}",
    );
}

#[tokio::test]
async fn an_item_selection_through_a_symbolic_link_is_never_read() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let outside = TempDir::new().expect("another folder");
    let target = outside.path().join("05 Paranoid Android.flac");
    flac(
        &target,
        &Fixture::compilation(Some("Paranoid Android"), Some(PARANOID)),
    );
    let linked_folder = item_download_on(
        &storage,
        &library,
        "slsk://a/Tales",
        library.paranoid,
        "Disc 1/05 Paranoid Android.flac",
    )
    .await;
    std::os::unix::fs::symlink(outside.path(), linked_folder.file("Disc 1"))
        .expect("a linked folder");
    let linked_file = item_download_on(
        &storage,
        &library,
        "slsk://b/Tales",
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    std::os::unix::fs::symlink(&target, linked_file.file("05 Paranoid Android.flac"))
        .expect("a linked file");
    let linked_download = item_download_on(
        &storage,
        &library,
        "slsk://c/Tales",
        library.paranoid,
        "05 Paranoid Android.flac",
    )
    .await;
    std::fs::remove_dir(linked_download.folder()).expect("the folder goes");
    std::os::unix::fs::symlink(outside.path(), linked_download.folder())
        .expect("a linked download");

    let results = [
        import_on(&storage, &linked_folder, "slsk://a/Tales").await,
        import_on(&storage, &linked_file, "slsk://b/Tales").await,
        import_on(&storage, &linked_download, "slsk://c/Tales").await,
    ];

    assert!(
        results
            .iter()
            .all(|result| matches!(result, Err(ImportError::NoMediaFile { .. }))),
        "a selection reached through a linked folder, a linked file or a linked download \
         is never read: {results:?}",
    );
}

#[tokio::test]
async fn an_item_download_that_is_the_file_itself_lands() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = one_file_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
        "Late Night Tales [0a1b2c3d].flac",
    )
    .await;
    flac(
        &download.dir.path().join("Late Night Tales [0a1b2c3d].flac"),
        &Fixture::compilation(None, Some(PARANOID)),
    );

    let outcomes = import_on(&storage, &download, ONE_FILE_JOB)
        .await
        .expect("the import");

    let landed = library.home("02 - Paranoid Android.flac");
    assert_eq!(
        (
            landed.clone(),
            vec![(landed.display().to_string(), Some(download.hint.grab_id))],
        ),
        (
            landed_path(&outcomes),
            recorded(&storage, library.paranoid).await
        ),
        "a download that is one audio file is the selected file, whatever name its daemon \
         gave it",
    );
}

#[tokio::test]
async fn an_item_download_that_is_a_non_audio_file_is_unusable() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let download = one_file_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
        "Late Night Tales.nfo",
    )
    .await;
    let stream = download.dir.path().join("05 Paranoid Android.flac");
    flac(&stream, &Fixture::compilation(None, Some(PARANOID)));
    std::fs::rename(&stream, download.dir.path().join("Late Night Tales.nfo"))
        .expect("the stream under a name of no audio format");

    let result = import_on(&storage, &download, ONE_FILE_JOB).await;

    assert!(
        matches!(result, Err(ImportError::NoMediaFile { .. })),
        "a one-file download that is no audio file reads as holding no audio, got {result:?}",
    );
}

#[tokio::test]
async fn an_item_download_that_is_a_symlink_is_not_read() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage).await;
    let outside = TempDir::new().expect("another folder");
    let target = outside.path().join("05 Paranoid Android.flac");
    flac(&target, &Fixture::compilation(None, Some(PARANOID)));
    let download = one_file_download(
        &storage,
        &library,
        library.paranoid,
        "05 Paranoid Android.flac",
        "Late Night Tales.flac",
    )
    .await;
    std::os::unix::fs::symlink(&target, download.dir.path().join("Late Night Tales.flac"))
        .expect("a linked download");

    let result = import_on(&storage, &download, ONE_FILE_JOB).await;

    assert!(
        matches!(result, Err(ImportError::NoMediaFile { .. })),
        "a one-file download that is a symbolic link is never read, got {result:?}",
    );
}

fn vorbis_comment(path: &Path, key: &str) -> Option<String> {
    let mut file = std::fs::File::open(path).expect("open");
    FlacFile::read_from(&mut file, ParseOptions::new())
        .expect("flac")
        .vorbis_comments()
        .and_then(|comments| comments.get(key))
        .map(str::to_owned)
}
