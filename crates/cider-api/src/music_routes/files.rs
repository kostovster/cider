//! `/api/albums/{album_id}/files` — the imported-file surface for the music
//! library.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{EditionExtra, MediaType, Track, TrackHistoryKind};
use cider_storage::{NewTrackHistory, Storage};

use crate::config_routes::time;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams};
use crate::music_routes::handlers;
use crate::music_routes::port::ArtistLibrary;
use crate::music_routes::view::TrackFileView;
use crate::search_missing;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/albums/{album_id}/files` — list every imported file backing the
/// album's tracks.
#[utoipa::path(
    get,
    path = "/api/albums/{album_id}/files",
    tag = "albums",
    params(("album_id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "Files backing the album", body = [TrackFileView]),
        (status = 404, description = "No such album")
    ),
    security(("api_key" = []))
)]
pub async fn list_album_files(
    State(storage): State<Storage>,
    Path(album_id): Path<i64>,
) -> Result<Json<Vec<TrackFileView>>, CiderError> {
    if storage.albums().by_id(album_id).await?.is_none() {
        return Err(CiderError::NotFound);
    }
    let tracks = storage.tracks().by_album(album_id).await?;
    let mut files = Vec::new();
    for track in &tracks {
        for file in storage.track_files().by_track(track.id).await? {
            files.push((track, file));
        }
    }
    let grabs: Vec<i64> = files
        .iter()
        .filter_map(|(_track, file)| file.grab_id)
        .collect();
    let item_grabs = storage.grab_tracks().item_grabs_among(&grabs).await?;
    let views = files
        .into_iter()
        .map(|(track, file)| {
            let grabbed_alone = file.grab_id.is_some_and(|grab| item_grabs.contains(&grab));
            TrackFileView::new(file, track, grabbed_alone)
        })
        .collect();
    Ok(Json(views))
}

/// `DELETE /api/albums/{album_id}/files/{file_id}` — remove one imported file.
///
/// 404 when the file does not exist, when it is not the echoed one (the id now
/// names another file), when its track does not belong
/// to the addressed album (an unknown album likewise cannot match any track),
/// or when it is removed or replaced while the delete runs. With
/// `delete_from_disk=true` the on-disk file is removed first, only when it lies
/// in a music root folder (409 with nothing removed otherwise; a file already
/// gone counts as removed). The row delete, a `deleted` history row on the
/// file's track and any blocklist entry then commit together or not at all; the
/// track / album / artist and their monitored state stay. A storage failure
/// therefore leaves the database unchanged, though with `delete_from_disk=true`
/// the file may already be gone from disk; retrying completes the delete.
///
/// `get_another_copy=true` monitors the album in that same commit and then
/// searches its missing tracks on a task of its own, which the answer does not
/// wait for. An optional track, which is never searched for, answers 409 with
/// nothing deleted.
#[utoipa::path(
    delete,
    path = "/api/albums/{album_id}/files/{file_id}",
    tag = "albums",
    params(
        ("album_id" = i64, Path, description = "Album id"),
        ("file_id" = i64, Path, description = "Track-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such album or file"),
        (status = 409, description = "The file lies outside every reachable music root folder, or another copy of an optional track was asked for; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the music library is not configured; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_album_file(
    State(library): State<Option<Arc<dyn ArtistLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((album_id, file_id)): Path<(i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    let files = storage.track_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let track = storage
        .tracks()
        .by_id(file.track_id)
        .await?
        .filter(|track| track.album_id == album_id)
        .ok_or(CiderError::NotFound)?;
    let artist_id = storage
        .albums()
        .by_id(album_id)
        .await?
        .ok_or(CiderError::NotFound)?
        .artist_id;
    if purpose.gets_another() {
        refuse_unsearched(&storage, &track).await?;
    }
    let origin =
        file_delete::resolve_origin(&storage, purpose, file.grab_id, Some(track.id)).await?;
    let outcome = file_delete::commit(
        &storage,
        MediaType::Music,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            let history = NewTrackHistory {
                track_id: track.id,
                kind: TrackHistoryKind::Deleted,
                release_title: None,
                created_at: now,
            };
            files
                .delete_recorded(file_id, &file.path, file.grab_id, &history, asked)
                .await
        },
    )
    .await?;
    file_delete::trace(
        "track",
        track.id,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
    );
    hub.publish_library(LibraryChange::new(
        MediaType::Music,
        LibraryAction::Changed,
        artist_id,
    ));
    if let Some(library) = searched_by {
        search_missing::start_after_add(hub, MediaType::Music, artist_id, async move {
            library
                .search_album_missing(album_id, time::now_whole_second())
                .await
        });
    }
    Ok(Json(outcome))
}

async fn refuse_unsearched(storage: &Storage, track: &Track) -> Result<(), CiderError> {
    let extras = storage.tracks().edition_extras(track.album_id).await?;
    match extras.get(&track.id) {
        Some(EditionExtra::Optional) => Err(CiderError::Conflict(
            "This track is optional, so cider never looks for a copy of it. Mark the track as \
             wanted first, or delete its file without getting another copy."
                .to_owned(),
        )),
        Some(EditionExtra::Wanted) | None => Ok(()),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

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
        Arc, ArtistLibrary, DeleteFileOutcome, DeleteFileParams, EditionExtra, EventHub,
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
        super::delete_album_file(State(None), storage, State(EventHub::new()), target, params).await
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

        let outcome =
            delete_album_file(State(storage.clone()), Path((album, file_id)), from_disk())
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
}

#[cfg(test)]
mod blocklist_grain_test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use axum::extract::{Path, State};
    use cider_common::api::AppQuery;
    use cider_core::{GrabStatus, GrabTargetKind, ReleaseType};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{
        GrabTarget, GrabbedBy, NewAlbum, NewGrab, NewGrabTrack, NewTrack, Storage,
    };
    use cider_test_support::file_grab_link::FileTable;

    use super::list_album_files;
    use super::test::{
        delete_album_file, library_root, searching_library, seeded_album, seeded_file,
    };
    use crate::file_delete::{DeleteFileOutcome, DeleteFileParams};
    use crate::ws::EventHub;

    const BLOCKLISTED: DeleteFileOutcome = DeleteFileOutcome::BLOCKLISTED;
    const UNRESOLVED: DeleteFileOutcome = DeleteFileOutcome::UNRESOLVED;
    const MISSING_GRAB_ID: i64 = 999;

    fn blocklisting(listed: &std::path::Path) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(false, true, &listed.to_string_lossy())
    }

    #[tokio::test]
    async fn deleting_a_track_file_blocklists_the_albums_release() {
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        let landed = album_grab(&storage, album, "rid-album", GrabStatus::Imported, 1_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
        link_file(&storage, file_id, Some(landed)).await;

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert!(outcome.0.blocklisted);
        let listed = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(1, listed.len());
        assert_eq!("rid-album", listed[0].release_id);
        assert_eq!(Some("mixtapetorrent".to_owned()), listed[0].indexer);
    }

    #[tokio::test]
    async fn blocking_the_release_of_a_file_grabbed_for_one_track_bars_it_for_that_track_alone() {
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        // Grabbed for another album, whose merge into this one brought the file here.
        let artist_id = storage
            .albums()
            .by_id(album)
            .await
            .expect("by_id")
            .expect("the album")
            .artist_id;
        let merged = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: "Animals (Remastered)".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("the other album")
            .id;
        let its_track = seeded_second_track(&storage, merged).await;
        let landed = album_grab(&storage, merged, "rid-mix", GrabStatus::Imported, 1_000).await;
        let _recorded = storage
            .grab_tracks()
            .insert(&NewGrabTrack {
                grab_id: landed,
                track_id: its_track,
                file: "05 - Pigs.flac",
            })
            .await
            .expect("the item grab's track");
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
        link_file(&storage, file_id, Some(landed)).await;
        let listed = list_album_files(State(storage.clone()), Path(album))
            .await
            .expect("the files list");

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (
                vec![true],
                DeleteFileOutcome::BARRED_FOR_TRACK,
                Vec::<String>::new(),
                vec!["rid-mix".to_owned()],
            ),
            (
                listed.0.iter().map(|file| file.grabbed_alone).collect(),
                outcome.0,
                blocklisted_releases(&storage).await,
                storage
                    .grab_refusals()
                    .barred_for_track(track, i64::MAX)
                    .await
                    .expect("the track's barred copies"),
            ),
        );
    }

    #[tokio::test]
    async fn an_album_with_no_landed_grab_reports_the_opt_in_found_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert!(!outcome.0.blocklisted);
        assert!(outcome.0.blocklist_unresolved);
        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_failed_blocklist_write_rolls_back_the_row_delete_and_history() {
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        let landed = album_grab(&storage, album, "rid-album", GrabStatus::Imported, 1_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
        link_file(&storage, file_id, Some(landed)).await;
        let before = (
            storage.track_files().by_id(file_id).await.expect("by_id"),
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("history"),
            storage.blocklist().list().await.expect("blocklist"),
        );
        cider_test_support::fail_inserts(&storage, "download_blocklist").await;

        let err = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect_err("a delete whose blocklist write fails reports an error");
        assert!(
            err.status().is_server_error(),
            "a failed blocklist write answers 5xx, got {}",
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
                storage.blocklist().list().await.expect("blocklist"),
            ),
            "a delete whose blocklist write fails keeps the file row and adds no history row",
        );
    }

    #[tokio::test]
    async fn deleting_a_track_file_blocklists_that_files_release_not_the_albums_newest() {
        // An album completed by a second release blocklisted that later
        // release when the operator deleted a track the first one landed.
        let TestStorage { storage, dir } = storage().await;
        let (album, first_track) = seeded_album(&storage).await;
        let second_track = seeded_second_track(&storage, album).await;
        let first = album_grab(&storage, album, "rid-first", GrabStatus::Imported, 1_000).await;
        let second = album_grab(&storage, album, "rid-second", GrabStatus::Imported, 2_000).await;
        let (first_file, path) = seeded_file(&storage, &dir, "01.flac", first_track).await;
        let (second_file, _path) = seeded_file(&storage, &dir, "02.flac", second_track).await;
        link_file(&storage, first_file, Some(first)).await;
        link_file(&storage, second_file, Some(second)).await;

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, first_file)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (BLOCKLISTED, vec!["rid-first".to_owned()]),
            (outcome.0, blocklisted_releases(&storage).await),
            "the deleted file's own release is blocklisted, not the album's newest",
        );
    }

    #[tokio::test]
    async fn a_track_file_that_names_no_grab_never_blames_the_release_of_another_track() {
        let TestStorage { storage, dir } = storage().await;
        library_root(&storage, &dir).await;
        let (album, scanned_track) = seeded_album(&storage).await;
        let landed_track = seeded_second_track(&storage, album).await;
        let landed = album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
        let (landed_file, _path) = seeded_file(&storage, &dir, "02.flac", landed_track).await;
        link_file(&storage, landed_file, Some(landed)).await;
        let (first, first_path) = seeded_file(&storage, &dir, "01.flac", scanned_track).await;
        let (second, second_path) = seeded_file(&storage, &dir, "01b.flac", scanned_track).await;
        let (library, _steps) = searching_library();

        let plain = delete_album_file(
            State(storage.clone()),
            Path((album, first)),
            blocklisting(&first_path),
        )
        .await
        .expect("delete");
        let another = super::delete_album_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((album, second)),
            DeleteFileParams::getting_another(&second_path.to_string_lossy(), 5),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, UNRESOLVED, Vec::<String>::new()),
            (plain.0, another.0, blocklisted_releases(&storage).await),
            "the release that landed the other track is not blamed, and the caller is told",
        );
    }

    #[tokio::test]
    async fn a_track_file_whose_grab_is_still_open_blocklists_nothing() {
        // Blocklisting a grab that is still open would let its download, still
        // present, import the file again on the next tick.
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
        let open = album_grab(&storage, album, "rid-open", GrabStatus::Grabbed, 2_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
        link_file(&storage, file_id, Some(open)).await;

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Vec::<String>::new()),
            (outcome.0, blocklisted_releases(&storage).await),
            "a file whose own grab is still open answers unresolved and blocklists nothing",
        );
    }

    #[tokio::test]
    async fn a_track_file_linked_to_a_missing_grab_blocklists_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (album, track) = seeded_album(&storage).await;
        album_grab(&storage, album, "rid-landed", GrabStatus::Imported, 1_000).await;
        let (file_id, path) = seeded_file(&storage, &dir, "01.flac", track).await;
        cider_test_support::file_grab_link::link_file_to_missing_grab(
            &storage,
            FileTable::Track,
            file_id,
            MISSING_GRAB_ID,
        )
        .await;

        let outcome = delete_album_file(
            State(storage.clone()),
            Path((album, file_id)),
            blocklisting(&path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Vec::<String>::new()),
            (outcome.0, blocklisted_releases(&storage).await),
            "a link to a grab row that is gone answers unresolved and never falls back \
             to the album's newest landed release",
        );
    }

    async fn seeded_second_track(storage: &Storage, album_id: i64) -> i64 {
        storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 2,
                title: "Dogs".to_owned(),
                duration_ms: Some(1_024_000),
            })
            .await
            .expect("second track")
            .id
    }

    async fn album_grab(
        storage: &Storage,
        album_id: i64,
        release_id: &str,
        status: GrabStatus,
        grabbed_at: i64,
    ) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id.to_owned(),
                title: format!("{release_id} title"),
                indexer: Some("mixtapetorrent".to_owned()),
                download_client: 1,
                external_id: Some(format!("hash-{release_id}")),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                by: GrabbedBy::Cider,
                status,
                grabbed_at,
            })
            .await
            .expect("grab")
            .id
    }

    async fn link_file(storage: &Storage, file_id: i64, grab_id: Option<i64>) {
        cider_test_support::file_grab_link::link_file_to_grab(
            storage,
            FileTable::Track,
            file_id,
            grab_id,
        )
        .await;
    }

    async fn blocklisted_releases(storage: &Storage) -> Vec<String> {
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| entry.release_id)
            .collect()
    }
}
