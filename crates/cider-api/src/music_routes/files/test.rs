use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{
    MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType, TrackFile,
    TrackHistory, TrackHistoryKind,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    BlocklistEntry, NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, Storage,
};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::{
    AdoptionLock, Arc, ArtistLibrary, DeleteFileOutcome, DeleteFileParams, EditionExtra, EventHub,
    LibraryAction, LibraryChange, list_album_files,
};
use crate::music_routes::test_fake::FakeArtistLibrary;
use crate::ws::ServerEvent;

const NOT_OPTED_IN: DeleteFileOutcome = DeleteFileOutcome::NOT_ASKED;

fn mbid(s: &str) -> MbId {
    MbId::try_from(s).expect("valid mbid")
}

pub(super) async fn seeded_album(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root folder");
    let quality = storage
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
        .expect("quality profile");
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
            mb_id: Some(mbid("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d")),
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: quality.id,
            root_folder_id: root.id,
            path: Some("/data/music/Pink Floyd".to_owned()),
            added_at: at(2_000),
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: Some(mbid("f22942a1-6f70-4f48-866e-238cb2308fbd")),
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(1_000)),
            monitored: true,
        })
        .await
        .expect("album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Pigs on the Wing 1".to_owned(),
            duration_ms: Some(85_000),
        })
        .await
        .expect("track");
    (album.id, track.id)
}

pub(super) async fn seeded_file(
    storage: &Storage,
    dir: &TempDir,
    name: &str,
    track_id: i64,
) -> (i64, std::path::PathBuf) {
    let path = dir.path().join(name);
    std::fs::write(&path, b"audio").expect("write fixture file");
    let file = storage
        .track_files()
        .insert(&cider_storage::test_util::track_file(
            track_id,
            path.to_string_lossy().into_owned(),
            5,
            Some(QualityTier::Flac),
            None,
            at(1_000),
        ))
        .await
        .expect("insert file");
    (file.id, path)
}

// The seeded files live in `dir`; a delete removes a file from disk only
// from a root folder.
pub(super) async fn library_root(storage: &Storage, dir: &TempDir) {
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: dir.path().to_string_lossy().into_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root folder over the seeded files");
}

fn keep_on_disk(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
    DeleteFileParams::echoing(false, false, &listed.to_string_lossy())
}

// Its steps end once the delete dropped the library without searching it.
pub(super) fn searching_library() -> (Arc<dyn ArtistLibrary>, UnboundedReceiver<String>) {
    let (steps_tx, steps) = unbounded_channel();
    (
        Arc::new(FakeArtistLibrary::default().report_steps(steps_tx)),
        steps,
    )
}

async fn unmonitor(storage: &Storage, album: i64) {
    storage
        .albums()
        .set_monitored(album, false)
        .await
        .expect("unmonitor");
}

async fn is_monitored(storage: &Storage, album: i64) -> bool {
    storage
        .albums()
        .by_id(album)
        .await
        .expect("by_id")
        .expect("the album")
        .monitored
}

// A delete that asks for no other copy needs no library configured.
pub(super) async fn delete_album_file(
    storage: State<Storage>,
    target: Path<(i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    super::delete_album_file(
        State(None),
        storage,
        State(EventHub::new()),
        State(AdoptionLock::default()),
        target,
        params,
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
struct DeleteFootprint {
    file: Option<TrackFile>,
    history: Vec<TrackHistory>,
    blocklist: Vec<BlocklistEntry>,
}

// Read back whole so "the delete applied nothing" is one comparison.
async fn delete_footprint(storage: &Storage, file_id: i64, track_id: i64) -> DeleteFootprint {
    DeleteFootprint {
        file: storage
            .track_files()
            .by_id(file_id)
            .await
            .expect("track file reads back"),
        history: storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("track history reads back"),
        blocklist: storage
            .blocklist()
            .list()
            .await
            .expect("blocklist reads back"),
    }
}

#[tokio::test]
async fn getting_another_copy_of_a_track_wants_and_searches_its_album_alone() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    unmonitor(&storage, album).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let (library, mut steps) = searching_library();
    let hub = EventHub::new();
    let mut frames = hub.subscribe();

    let outcome = super::delete_album_file(
        State(Some(library)),
        State(storage.clone()),
        State(hub),
        State(AdoptionLock::default()),
        Path((album, file_id)),
        DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
    )
    .await
    .expect("delete");
    let searched = [steps.recv().await, steps.recv().await];

    let artist = storage
        .albums()
        .by_id(album)
        .await
        .expect("by_id")
        .expect("the album")
        .artist_id;
    assert_eq!(
        (
            DeleteFileOutcome::UNRESOLVED,
            false,
            None,
            true,
            [Some(format!("album {album}")), None],
            [changed(artist), changed(artist)],
        ),
        (
            outcome.0,
            path.exists(),
            storage.track_files().by_id(file_id).await.expect("by_id"),
            is_monitored(&storage, album).await,
            searched,
            [
                frames.recv().await.expect("a frame"),
                frames.recv().await.expect("a frame"),
            ],
        ),
        "the file goes, its album is wanted, only that album is searched, and open pages \
             are told of the artist at once and when the search ended",
    );
}

fn changed(artist: i64) -> ServerEvent {
    ServerEvent::LibraryUpdate(LibraryChange::new(
        MediaType::Music,
        LibraryAction::Changed,
        artist,
    ))
}

#[tokio::test]
async fn deleting_a_file_tells_open_pages_of_its_artist() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let artist = storage
        .albums()
        .by_id(album)
        .await
        .expect("by_id")
        .expect("the album")
        .artist_id;
    let hub = EventHub::new();
    let mut frames = hub.subscribe();

    let _outcome = super::delete_album_file(
        State(None),
        State(storage.clone()),
        State(hub),
        State(AdoptionLock::default()),
        Path((album, file_id)),
        DeleteFileParams::echoing(false, false, &path.to_string_lossy()),
    )
    .await
    .expect("delete");

    assert_eq!(Ok(changed(artist)), frames.try_recv());
}

#[tokio::test]
async fn another_copy_of_an_optional_track_is_refused_until_the_track_is_wanted() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    unmonitor(&storage, album).await;
    storage
        .tracks()
        .mark_edition_extras(album, &[track], at(3))
        .await
        .expect("mark the track off the standard edition");
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let before = delete_footprint(&storage, file_id, track).await;
    let (library, mut steps) = searching_library();

    let refused = super::delete_album_file(
        State(Some(library)),
        State(storage.clone()),
        State(EventHub::new()),
        State(AdoptionLock::default()),
        Path((album, file_id)),
        DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
    )
    .await
    .map(|outcome| outcome.0)
    .map_err(|err| (err.status(), err.to_string()));

    assert_eq!(
        (
            Err((
                StatusCode::CONFLICT,
                "conflict: This track is optional, so cider never looks for a copy of it. \
                     Mark the track as wanted first, or delete its file without getting \
                     another copy."
                    .to_owned()
            )),
            true,
            before,
            false,
            None,
        ),
        (
            refused,
            path.exists(),
            delete_footprint(&storage, file_id, track).await,
            is_monitored(&storage, album).await,
            steps.recv().await,
        ),
        "an optional track is never searched for, so its file stays",
    );

    storage
        .tracks()
        .set_edition_extra(album, track, EditionExtra::Wanted)
        .await
        .expect("want the track");
    let (library, mut steps) = searching_library();
    let _outcome = super::delete_album_file(
        State(Some(library)),
        State(storage.clone()),
        State(EventHub::new()),
        State(AdoptionLock::default()),
        Path((album, file_id)),
        DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
    )
    .await
    .expect("a wanted track gets another copy");
    assert_eq!(Some(format!("album {album}")), steps.recv().await);
}

#[tokio::test]
async fn getting_another_copy_with_no_music_library_configured_deletes_nothing() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    unmonitor(&storage, album).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let before = delete_footprint(&storage, file_id, track).await;

    let refused = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
    )
    .await
    .map(|outcome| outcome.0)
    .map_err(|err| err.status());

    assert_eq!(
        (Err(StatusCode::SERVICE_UNAVAILABLE), true, before, false),
        (
            refused,
            path.exists(),
            delete_footprint(&storage, file_id, track).await,
            is_monitored(&storage, album).await,
        ),
    );
}

#[tokio::test]
async fn getting_another_copy_of_a_track_file_changed_or_outside_every_root_does_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    unmonitor(&storage, album).await;
    let (file_id, path) = seeded_file(&storage, &dir, "outside.flac", track).await;
    let before = delete_footprint(&storage, file_id, track).await;

    let mut answers = Vec::new();
    for listed_size in [9, 5] {
        let (library, mut steps) = searching_library();
        let answer = super::delete_album_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            State(AdoptionLock::default()),
            Path((album, file_id)),
            DeleteFileParams::getting_another(&path.to_string_lossy(), listed_size),
        )
        .await;
        answers.push((
            answer.err().map(|err| err.status()),
            steps.recv().await,
            is_monitored(&storage, album).await,
        ));
    }

    assert_eq!(
        (
            vec![
                (Some(StatusCode::NOT_FOUND), None, false),
                (Some(StatusCode::CONFLICT), None, false),
            ],
            true,
            before,
        ),
        (
            answers,
            path.exists(),
            delete_footprint(&storage, file_id, track).await,
        ),
    );
}

#[tokio::test]
async fn a_stale_path_echo_on_a_reused_id_deletes_nothing_and_answers_404() {
    // A track file row's id is reused once it is the highest freed
    // one, so a page still listing the old file sends an id that now names
    // another. Its path echo no longer matches the row.
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, replacement) = seeded_file(&storage, &dir, "01 - Pigs.flac", track).await;
    let listed = dir.path().join("01 - Pigs (2011 Remaster).mp3");
    let before = delete_footprint(&storage, file_id, track).await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, true, &listed.to_string_lossy()),
    )
    .await;

    assert_eq!(
        (Err(StatusCode::NOT_FOUND), true, before),
        (
            outcome.map(|_| ()).map_err(|err| err.status()),
            replacement.exists(),
            delete_footprint(&storage, file_id, track).await,
        ),
        "a delete echoing a path the row no longer holds answers 404, leaves the \
             replacement on disk, and writes no row",
    );
}

#[tokio::test]
async fn a_stale_path_echo_answers_404_before_resolving_the_release_to_blocklist() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, _path) = seeded_file(&storage, &dir, "01 - Pigs.flac", track).await;
    let listed = dir.path().join("01 - Pigs (2011 Remaster).mp3");
    cider_test_support::drop_table(&storage, "grab_history").await;

    let outcome = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::echoing(false, true, &listed.to_string_lossy()),
    )
    .await;

    assert_eq!(
        Err(StatusCode::NOT_FOUND),
        outcome.map(|_| ()).map_err(|err| err.status()),
        "a stale echo is refused before the blocklist resolution runs",
    );
}

#[tokio::test]
async fn a_non_ascii_path_echo_deletes_only_on_a_byte_exact_match() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    let name = "01 - Bj\u{f6}rk \u{2014} \u{30cf}\u{30a4}.flac";
    let (file_id, on_disk) = seeded_file(&storage, &dir, name, track).await;
    let decomposed = dir
        .path()
        .join("01 - Bjo\u{308}rk \u{2014} \u{30cf}\u{30a4}.flac");

    let mismatch = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, false, &decomposed.to_string_lossy()),
    )
    .await
    .map(|_| ())
    .map_err(|err| err.status());
    let kept = on_disk.exists();
    let exact = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, false, &on_disk.to_string_lossy()),
    )
    .await
    .map(|outcome| outcome.0)
    .map_err(|err| err.status());

    assert_eq!(
        (Err(StatusCode::NOT_FOUND), true, Ok(NOT_OPTED_IN), false),
        (mismatch, kept, exact, on_disk.exists()),
        "a decomposed echo of a precomposed path is refused and unlinks nothing; the \
             byte-exact echo, percent-encoded as the page sends it, deletes the file",
    );
}

#[tokio::test]
async fn list_returns_the_album_files_with_track_linkage() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, _path) = seeded_file(&storage, &dir, "01.flac", track).await;

    let listed = list_album_files(State(storage), Path(album))
        .await
        .expect("list");
    assert_eq!(1, listed.0.len());
    assert_eq!(file_id, listed.0[0].id);
    assert_eq!(track, listed.0[0].track_id);
    assert_eq!(1, listed.0[0].track_number);
    assert_eq!(Some("Flac".to_owned()), listed.0[0].quality);
}

#[tokio::test]
async fn list_orders_files_by_slot_then_by_import_time() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, opener) = seeded_album(&storage).await;
    let mut tracks = Vec::new();
    for (disc_number, track_number, title) in [
        (2, 1, "Dogs"),
        (1, 3, "Sheep"),
        (1, 2, "Pigs (Three Different Ones)"),
    ] {
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album,
                mb_id: None,
                disc_number,
                track_number,
                title: title.to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track");
        tracks.push(track.id);
    }
    let [dogs, sheep, _pigs_without_a_file] = tracks[..] else {
        panic!("three tracks were created");
    };
    for (track_id, path, imported_at) in [
        (dogs, "/data/music/dogs.flac", 10),
        (sheep, "/data/music/sheep-late.flac", 30),
        (sheep, "/data/music/sheep-early.flac", 20),
        (opener, "/data/music/opener.flac", 40),
    ] {
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_id,
                path.to_owned(),
                5,
                Some(QualityTier::Flac),
                None,
                at(imported_at),
            ))
            .await
            .expect("insert file");
    }

    let listed: Vec<(String, String)> = list_album_files(State(storage), Path(album))
        .await
        .expect("list")
        .0
        .into_iter()
        .map(|file| (file.track_title, file.path))
        .collect();

    assert_eq!(
        [
            ("Pigs on the Wing 1", "/data/music/opener.flac"),
            ("Sheep", "/data/music/sheep-early.flac"),
            ("Sheep", "/data/music/sheep-late.flac"),
            ("Dogs", "/data/music/dogs.flac"),
        ]
        .map(|(title, path)| (title.to_owned(), path.to_owned()))
        .to_vec(),
        listed,
        "disc by disc and track by track, a track's oldest file first",
    );
}

#[tokio::test]
async fn list_404s_on_unknown_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (album, _track) = seeded_album(&storage).await;
    let err = list_album_files(State(storage), Path(album + 1)).await;
    assert!(matches!(err, Err(CiderError::NotFound)));
}

#[tokio::test]
async fn delete_removes_the_row_and_records_deleted_history() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;

    let status = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        keep_on_disk(&path),
    )
    .await
    .expect("delete");
    assert_eq!(NOT_OPTED_IN, status.0);
    assert_eq!(
        None,
        storage.track_files().by_id(file_id).await.expect("by_id"),
    );
    assert!(path.exists(), "delete_from_disk=false keeps the disk file");
    let trail = storage
        .track_history()
        .by_track(track)
        .await
        .expect("history");
    assert_eq!(
        1,
        trail
            .iter()
            .filter(|row| row.kind == TrackHistoryKind::Deleted)
            .count(),
        "the file's track gets one deleted history row",
    );
}

#[tokio::test]
async fn delete_from_disk_removes_the_file() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;

    let status = delete_album_file(
        State(storage),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
    )
    .await
    .expect("delete");
    assert_eq!(NOT_OPTED_IN, status.0);
    assert!(
        !path.exists(),
        "delete_from_disk=true removes the disk file"
    );
}

#[tokio::test]
async fn a_track_file_deleted_from_disk_takes_the_album_folder_it_emptied() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    let artist_folder = dir.path().join("Pink Floyd");
    let album_folder = artist_folder.join("Animals (1977)");
    std::fs::create_dir_all(&album_folder).expect("album folder");
    let (file_id, path) = seeded_file(
        &storage,
        &dir,
        "Pink Floyd/Animals (1977)/01 - Pigs on the Wing 1.flac",
        track,
    )
    .await;

    let outcome = delete_album_file(
        State(storage),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
    )
    .await
    .map(|outcome| outcome.0);

    assert_eq!(
        (Ok(NOT_OPTED_IN), false, true),
        (
            outcome.map_err(|err| err.status()),
            album_folder.exists(),
            artist_folder.is_dir(),
        ),
        "the album's only file goes with the album folder it emptied; the artist folder stays",
    );
}

#[tokio::test]
async fn a_file_outside_every_music_root_is_refused_and_kept() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "outside.flac", track).await;
    let before = delete_footprint(&storage, file_id, track).await;

    let refused = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        DeleteFileParams::echoing(true, false, &path.to_string_lossy()),
    )
    .await
    .map(|outcome| outcome.0);

    assert_eq!(
        (Some(StatusCode::CONFLICT), true, before),
        (
            refused.err().map(|err| err.status()),
            path.exists(),
            delete_footprint(&storage, file_id, track).await,
        ),
        "a file outside every music root answers 409 and keeps the file and its row",
    );
}

#[tokio::test]
async fn delete_404s_when_file_track_is_not_in_the_album() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;

    let err = delete_album_file(
        State(storage.clone()),
        Path((album + 1, file_id)),
        keep_on_disk(&path),
    )
    .await;
    assert!(matches!(err, Err(CiderError::NotFound)));
    assert!(
        storage
            .track_files()
            .by_id(file_id)
            .await
            .expect("by_id")
            .is_some(),
        "a 404 must not delete anything",
    );
    assert!(path.exists());
}

#[tokio::test]
async fn delete_404s_on_unknown_file() {
    let TestStorage { storage, dir } = storage().await;
    let (album, _track) = seeded_album(&storage).await;
    let err = delete_album_file(
        State(storage),
        Path((album, 9_999)),
        keep_on_disk(&dir.path().join("never-listed.flac")),
    )
    .await;
    assert!(matches!(err, Err(CiderError::NotFound)));
}

#[tokio::test]
async fn a_failed_history_write_applies_nothing() {
    let TestStorage { storage, dir } = storage().await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let before = (
        storage.track_files().by_id(file_id).await.expect("by_id"),
        storage
            .track_history()
            .by_track(track)
            .await
            .expect("history"),
    );
    cider_test_support::fail_inserts(&storage, "track_history").await;

    let err = delete_album_file(
        State(storage.clone()),
        Path((album, file_id)),
        keep_on_disk(&path),
    )
    .await
    .expect_err("a delete whose history write fails reports an error");
    assert!(
        err.status().is_server_error(),
        "a failed history write answers 5xx, got {}",
        err.status()
    );
    assert_eq!(
        before,
        (
            storage.track_files().by_id(file_id).await.expect("by_id"),
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("history"),
        ),
        "a delete whose history write fails keeps the file row and adds no history row",
    );
}

#[tokio::test]
async fn retrying_after_a_failed_history_write_completes_the_delete() {
    let TestStorage { storage, dir } = storage().await;
    library_root(&storage, &dir).await;
    let (album, track) = seeded_album(&storage).await;
    let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
    let from_disk = || DeleteFileParams::echoing(true, false, &path.to_string_lossy());
    cider_test_support::fail_inserts(&storage, "track_history").await;
    delete_album_file(State(storage.clone()), Path((album, file_id)), from_disk())
        .await
        .expect_err("the first attempt fails on the armed history fault");
    assert!(
        !path.exists(),
        "the disk delete runs before the database writes, so the retry finds the file already gone",
    );
    cider_test_support::clear_insert_fault(&storage, "track_history").await;

    let outcome = delete_album_file(State(storage.clone()), Path((album, file_id)), from_disk())
        .await
        .expect("the retried delete succeeds once the fault clears");
    assert_eq!(
        NOT_OPTED_IN, outcome.0,
        "the retried delete did not opt in, so it blocklists nothing"
    );
    // Deliberately partial: history rows are compared by `kind` only; their
    // `id`, `track_id`, `release_title` and `created_at` are not what the
    // retry proves.
    assert_eq!(
        (None, vec![TrackHistoryKind::Deleted]),
        (
            storage.track_files().by_id(file_id).await.expect("by_id"),
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("history")
                .iter()
                .map(|row| row.kind)
                .collect::<Vec<_>>(),
        ),
        "the retry removes the file row and records exactly one delete",
    );
}
