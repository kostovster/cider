// The tests share this binary's one `LogCapture`: their lines are told apart by each test's own library root.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use cider_common::log_capture::LogCapture;
use cider_core::{
    Album, MediaType, QualityProfile, QualityTier, ReleaseType, Track, TrackHistoryKind,
};
use cider_import::AdoptionLock;
use cider_import::music::rejudge::{self, RejudgeSources, RejudgeSummary};
use cider_import::music::unrecorded;
use cider_storage::test_util::{TestStorage, at, quality_profile, storage};
use cider_storage::{NewTrack, NewTrackFile, Storage};
use cider_test_support::{FakeMusicMetadataProvider, media_files};
use lofty::config::WriteOptions;
use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
use lofty::tag::{Tag, TagType};
use tempfile::TempDir;

use self::common::music::{
    self, AlbumSpec, ArtistSpec, MetadataProfile, Profile, SeededAlbum, TrackSpec,
};
use self::common::track_files;

// `pub`: this binary uses only part of the module, and a private module's unused items fail the build as dead code.
pub mod common;

const ARTIST: &str = "Crazy P";
const ARTIST_MB: &str = "45644225-982e-4b76-a529-d8f9688e9a7d";
const ALBUM: &str = "Stop Space Return";
const ALBUM_RG: &str = "84aa060b-5cf9-49a5-9d76-0e87d1533a78";

const HELD: (&str, u64) = ("Too Far (live version)", 334_000);
const HOT_TODDY: (&str, u64) = ("Never Gonna Reach Me (Hot Toddy remix)", 554_000);
const MINX: (&str, u64) = ("Back 2 Love (Minx remix)", 354_495);

const NOTHING: Counts = Counts {
    recorded: 0,
    refused: 0,
};
const ONE_RECORDED: Counts = Counts {
    recorded: 1,
    refused: 0,
};
const ONE_REFUSED: Counts = Counts {
    recorded: 0,
    refused: 1,
};

// Leaves out `RecordSummary::artists`, which ciderd's test of the frames it sends covers.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    recorded: usize,
    refused: usize,
}

struct Library {
    root: TempDir,
    album: Album,
    missing: Track,
}

impl Library {
    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(ARTIST).join(ALBUM).join(name)
    }

    fn own_name(&self) -> PathBuf {
        self.file(&format!("02 - {}.flac", self.missing.title))
    }
}

#[derive(Clone, Copy)]
struct Tags<'tag> {
    number: u32,
    title: &'tag str,
    album: &'tag str,
}

async fn library(storage: &Storage, missing: (&str, Option<u64>), monitored: bool) -> Library {
    let root = TempDir::new().expect("library root");
    let artist_id = music::seed_artist(
        storage,
        ArtistSpec {
            root: root.path(),
            profile: Profile::Own(QualityProfile {
                upgrade_allowed: false,
                ..quality_profile(
                    "Lossless",
                    MediaType::Music,
                    &[QualityTier::Flac],
                    QualityTier::Flac,
                )
            }),
            metadata: MetadataProfile::Default,
            name: ARTIST,
            sort_name: ARTIST,
            mb_id: Some(ARTIST_MB),
        },
    )
    .await;
    let SeededAlbum { album, tracks } = music::seed_album(
        storage,
        artist_id,
        &AlbumSpec {
            title: ALBUM,
            mb_id: Some(ALBUM_RG),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored,
            tracks: &[
                TrackSpec {
                    disc: 1,
                    number: 1,
                    title: HELD.0,
                    length_ms: Some(i64::try_from(HELD.1).expect("fits")),
                    recording: None,
                },
                TrackSpec {
                    disc: 1,
                    number: 2,
                    title: missing.0,
                    length_ms: missing.1.map(|ms| i64::try_from(ms).expect("fits")),
                    recording: None,
                },
            ],
        },
    )
    .await;
    let [held, missing] = <[Track; 2]>::try_from(tracks).expect("the two tracks seeded");
    let library = Library {
        root,
        album,
        missing,
    };
    let file = library.file(&format!("01 - {}.flac", HELD.0));
    flac(&file, HELD.1, named(1, HELD.0));
    record(storage, held.id, &file).await;
    library
}

async fn track(
    storage: &Storage,
    album_id: i64,
    number: u16,
    title: &str,
    length_ms: Option<u64>,
) -> Track {
    storage
        .tracks()
        .create(&NewTrack {
            album_id,
            mb_id: None,
            disc_number: 1,
            track_number: number,
            title: title.to_owned(),
            duration_ms: length_ms.map(|ms| i64::try_from(ms).expect("fits")),
        })
        .await
        .expect("track")
}

const fn named(number: u32, title: &str) -> Tags<'_> {
    Tags {
        number,
        title,
        album: ALBUM,
    }
}

fn flac(path: &Path, length_ms: u64, tags: Tags<'_>) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    let stream =
        media_files::flac(Duration::from_millis(length_ms), 16, 44_100).expect("a FLAC stream");
    std::fs::write(path, stream).expect("write the stream");
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.set_track(tags.number);
    tag.set_title(tags.title.to_owned());
    tag.set_album(tags.album.to_owned());
    tag.set_artist(ARTIST.to_owned());
    tag.insert_text(ItemKey::AlbumArtist, ARTIST.to_owned());
    tag.save_to_path(path, WriteOptions::default())
        .expect("save the tags");
}

async fn record(storage: &Storage, track_id: i64, path: &Path) -> i64 {
    let file = NewTrackFile {
        track_id,
        path: path.display().to_string(),
        size_bytes: std::fs::metadata(path).expect("stat").len(),
        quality: Some(QualityTier::Flac),
        parsed: None,
        imported_at: at(100),
        grab_id: None,
    };
    storage
        .track_files()
        .record_landed(std::slice::from_ref(&file), None)
        .await
        .expect("record the file");
    storage
        .track_files()
        .by_path(&file.path)
        .await
        .expect("read the file")
        .expect("the recorded file")
        .id
}

async fn run(storage: &Storage) -> Counts {
    let summary = unrecorded::run(storage, &AdoptionLock::default(), at(5_000)).await;
    Counts {
        recorded: summary.recorded,
        refused: summary.refused,
    }
}

fn left_for(log: &LogCapture, file: &Path, reason: &str) -> bool {
    log.has_line_with(&[
        " INFO ",
        "left a file unrecorded at a missing track's own name",
        &file.display().to_string(),
        reason,
    ])
}

async fn delete_by_operator(storage: &Storage, track: &Track, row: i64, file: &Path) -> bool {
    storage
        .track_files()
        .delete_recorded(
            row,
            &file.display().to_string(),
            track.id,
            None,
            at(200),
            None,
        )
        .await
        .expect("delete the record alone")
}

async fn history(storage: &Storage, track: &Track) -> Vec<TrackHistoryKind> {
    storage
        .track_history()
        .by_track(track.id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

#[tokio::test]
async fn a_file_at_a_missing_tracks_name_is_recorded_where_it_lies_and_only_once() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let file = library.own_name();
    flac(&file, 354_534, named(2, "Back 2 Love (DJ Minx Remix)"));
    let bytes = std::fs::read(&file).expect("read");

    let runs = (run(&storage).await, run(&storage).await);

    assert_eq!(
        (
            (ONE_RECORDED, NOTHING),
            vec![file.display().to_string()],
            vec![TrackHistoryKind::Imported],
            bytes,
        ),
        (
            runs,
            track_files::recorded(&storage, library.missing.id).await,
            history(&storage, &library.missing).await,
            std::fs::read(&file).expect("read"),
        ),
        "the first run records the file untouched, the second finds nothing to record",
    );
}

#[tokio::test]
async fn another_recordings_file_at_a_missing_tracks_name_stays_unrecorded_and_is_logged() {
    let log = LogCapture::ciderd();
    // Numbered as on the release it came from, then as on this album.
    for number in [5, 2] {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage, (HOT_TODDY.0, Some(HOT_TODDY.1)), true).await;
        let file = library.own_name();
        flac(
            &file,
            580_364,
            Tags {
                number,
                title: "Never Gonna Reach Me (Hot Toddy Remix)",
                album: "Remixed",
            },
        );

        let summary = run(&storage).await;

        assert_eq!(
            (ONE_REFUSED, Vec::<String>::new(), true),
            (
                summary,
                track_files::recorded(&storage, library.missing.id).await,
                file.exists(),
            ),
            "a file numbered {number} and 26 s longer than its track stays as it is",
        );
        assert!(
            left_for(log, &file, "its length is not the track's"),
            "the refusal reaches the production log with its reason; log:\n{}",
            log.text(),
        );
    }
}

#[tokio::test]
async fn a_file_of_a_track_storing_no_length_stays_unrecorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(&storage, (MINX.0, None), true).await;
    flac(&library.own_name(), MINX.1, named(2, MINX.0));

    assert_eq!(
        (ONE_REFUSED, Vec::<String>::new(), true),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            left_for(
                log,
                &library.own_name(),
                "its length or the track's is not known",
            ),
        ),
        "no length shows the file is the track's",
    );
}

#[tokio::test]
async fn a_file_the_operator_removed_from_the_library_stays_out_of_it() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let file = library.own_name();
    flac(&file, MINX.1, named(2, MINX.0));
    let row = record(&storage, library.missing.id, &file).await;
    let removed = delete_by_operator(&storage, &library.missing, row, &file).await;

    assert_eq!(
        (true, ONE_REFUSED, Vec::<String>::new(), true, true),
        (
            removed,
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            file.exists(),
            left_for(log, &file, "a file of the track was deleted by hand"),
        ),
        "the file the operator kept on disk is not brought back",
    );
}

#[tokio::test]
async fn a_file_the_operator_removed_from_one_track_never_returns_on_another() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(
        &storage,
        (
            "Sabor Tropical (DJ Sabo ft. Dario Boente Remix)",
            Some(416_418),
        ),
        true,
    )
    .await;
    let instrumental = track(
        &storage,
        library.album.id,
        3,
        "Sabor Tropical (DJ Sabo ft. Dario Boente Instrumental)",
        Some(415_514),
    )
    .await;
    let file = library.own_name();
    flac(
        &file,
        416_470,
        named(2, "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)"),
    );
    let row = record(&storage, instrumental.id, &file).await;
    let removed = delete_by_operator(&storage, &instrumental, row, &file).await;

    assert_eq!(
        (true, ONE_REFUSED, Vec::<String>::new(), true),
        (
            removed,
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            left_for(log, &file, "the file was deleted from the library by hand"),
        ),
        "the remix, recorded on the instrumental and removed there, stays out of its own track too",
    );
}

#[tokio::test]
async fn a_file_moved_before_the_operator_removed_it_never_returns_at_its_new_path() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let other = track(&storage, library.album.id, 3, "Another song", None).await;
    let landed = library.file("03 - Another song.flac");
    flac(&landed, MINX.1, named(2, MINX.0));
    let row = record(&storage, other.id, &landed).await;
    let file = library.own_name();
    std::fs::rename(&landed, &file).expect("move the file");
    let files = storage.track_files();
    let read = files.by_id(row).await.expect("by_id").expect("the row");
    let moved = files
        .relocate(
            &read,
            &file.display().to_string(),
            read.size_bytes,
            read.quality,
        )
        .await
        .expect("move the row");
    let removed = delete_by_operator(&storage, &other, row, &file).await;

    let rejudged = rejudge::run(
        &RejudgeSources {
            storage: &storage,
            listings: &FakeMusicMetadataProvider::new(),
            fingerprints: None,
            stopping: &AtomicBool::new(false),
        },
        &AdoptionLock::default(),
        &[],
        at(4_000),
    )
    .await;

    assert_eq!(
        (
            (true, true),
            RejudgeSummary::default(),
            ONE_REFUSED,
            [Vec::<String>::new(), Vec::new()],
            (true, true),
        ),
        (
            (moved, removed),
            rejudged,
            run(&storage).await,
            [
                track_files::recorded(&storage, library.missing.id).await,
                track_files::recorded(&storage, other.id).await,
            ],
            (
                file.exists(),
                left_for(log, &file, "the file was deleted from the library by hand"),
            ),
        ),
        "the file, kept on disk under the name of the track its tags name, stays out of the \
         library at the path it was moved to",
    );
}

#[tokio::test]
async fn an_album_holding_only_an_optional_tracks_file_is_read_too() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let held = library.file(&format!("01 - {}.flac", HELD.0));
    let first = storage
        .tracks()
        .by_album(library.album.id)
        .await
        .expect("tracks")
        .remove(0);
    let row = storage
        .track_files()
        .by_track(first.id)
        .await
        .expect("files")
        .remove(0);
    // A track holding a file is never marked, so its record goes for the mark.
    storage
        .track_files()
        .delete_vanished(row.id, &row.path, first.id, at(150))
        .await
        .expect("drop the record");
    storage
        .tracks()
        .mark_edition_extras(library.album.id, &[first.id], at(160))
        .await
        .expect("mark the track optional");
    record(&storage, first.id, &held).await;
    flac(&library.own_name(), MINX.1, named(2, MINX.0));

    assert_eq!(
        (ONE_RECORDED, vec![library.own_name().display().to_string()],),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
        ),
        "a file on a track off the standard edition makes the album one that holds files",
    );
}

#[tokio::test]
async fn a_file_that_may_not_be_recorded_never_wins_the_track_from_one_that_may() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let right = library.own_name();
    flac(&right, 354_534, named(2, "Back 2 Love (DJ Minx Remix)"));
    flac(&library.file("other rip.flac"), 400_000, named(2, MINX.0));

    assert_eq!(
        (ONE_RECORDED, vec![right.display().to_string()]),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
        ),
        "the other rip names the track as written but runs 45 s longer",
    );
}

#[tokio::test]
async fn two_files_of_other_content_claiming_one_track_both_stay_unrecorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    // Each within 2 s of the track, 3.8 s apart: past the length bar of one content.
    flac(&library.own_name(), MINX.1 - 1_900, named(2, MINX.0));
    flac(
        &library.file("other rip.flac"),
        MINX.1 + 1_900,
        named(2, MINX.0),
    );

    assert_eq!(
        (ONE_REFUSED, Vec::<String>::new(), true),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            left_for(
                log,
                &library.own_name(),
                "another file claims the track too",
            ),
        ),
        "nothing says which of the two is the track's",
    );
}

#[tokio::test]
async fn a_file_of_the_tracks_length_tagged_as_another_song_stays_unrecorded() {
    let TestStorage { storage, dir: _db } = storage().await;
    let log = LogCapture::ciderd();
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    flac(&library.own_name(), MINX.1, named(2, "Caught Up"));

    assert_eq!(
        (ONE_REFUSED, Vec::<String>::new(), true),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            left_for(log, &library.own_name(), "its tags do not name the track"),
        ),
        "the name on disk and the length do not make it the track",
    );
}

#[tokio::test]
async fn a_file_that_vanished_and_came_back_is_recorded_again() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let file = library.own_name();
    flac(&file, MINX.1, named(2, MINX.0));
    let row = record(&storage, library.missing.id, &file).await;
    let path = file.display().to_string();
    let retired = storage
        .track_files()
        .delete_vanished(row, &path, library.missing.id, at(200))
        .await
        .expect("retire the vanished file");

    assert_eq!(
        (true, ONE_RECORDED, vec![path]),
        (
            retired,
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await
        ),
        "a file only lost from disk is recorded once it is back",
    );
}

#[tokio::test]
async fn the_files_of_an_album_or_artist_the_operator_deleted_stay_unrecorded() {
    for artist_too in [false, true] {
        let TestStorage { storage, dir: _db } = storage().await;
        let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
        flac(&library.own_name(), MINX.1, named(2, MINX.0));
        if artist_too {
            let _ = storage
                .artists()
                .delete_by_operator(library.album.artist_id)
                .await
                .expect("delete the artist");
        } else {
            let _ = storage
                .albums()
                .delete_by_operator(library.album.id)
                .await
                .expect("delete the album");
        }

        assert_eq!(
            (NOTHING, 0, true),
            (
                run(&storage).await,
                storage
                    .track_files()
                    .all_paths()
                    .await
                    .expect("paths")
                    .len(),
                library.own_name().exists(),
            ),
            "nothing is recorded again after the delete (artist too: {artist_too})",
        );
    }
}

#[tokio::test]
async fn an_unmonitored_albums_file_is_recorded_and_its_refusals_go_uncounted() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), false).await;
    let other = track(
        &storage,
        library.album.id,
        3,
        HOT_TODDY.0,
        Some(HOT_TODDY.1),
    )
    .await;
    flac(&library.own_name(), MINX.1, named(2, MINX.0));
    flac(
        &library.file(&format!("03 - {}.flac", HOT_TODDY.0)),
        580_364,
        named(3, HOT_TODDY.0),
    );

    assert_eq!(
        (
            ONE_RECORDED,
            vec![library.own_name().display().to_string()],
            Vec::<String>::new(),
        ),
        (
            run(&storage).await,
            track_files::recorded(&storage, library.missing.id).await,
            track_files::recorded(&storage, other.id).await,
        ),
        "the matching file is recorded, the other left without a word",
    );
}

#[tokio::test]
async fn copies_an_album_rescan_would_delete_stay_on_disk() {
    let TestStorage { storage, dir: _db } = storage().await;
    let library = library(&storage, (MINX.0, Some(MINX.1)), true).await;
    let of_the_held = library.file("01 - copy of the held track.flac");
    flac(&of_the_held, HELD.1, named(1, HELD.0));
    let twin = library.file("02 - second copy.flac");
    flac(&library.own_name(), MINX.1, named(2, MINX.0));
    flac(&twin, MINX.1, named(2, MINX.0));

    let summary = run(&storage).await;

    assert_eq!(
        (1, 1, true, true, true),
        (
            summary.recorded,
            track_files::recorded(&storage, library.missing.id)
                .await
                .len(),
            of_the_held.exists(),
            twin.exists(),
            library.own_name().exists(),
        ),
        "one copy fills the missing track and every file stays",
    );
}
